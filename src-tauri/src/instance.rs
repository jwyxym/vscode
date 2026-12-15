//! Single-user rendezvous. Only folder and file open requests cross the process boundary.
use crate::{Pending, cli::Launch, workspace::{Workspace, workspace_id}};
use std::{
	fs::{self, File, OpenOptions},
	io::{self, Read, Write},
	net::{Ipv4Addr, Shutdown, SocketAddrV4, TcpListener, TcpStream},
	path::Path,
	sync::Mutex,
	thread,
	time::Duration,
};
use tauri::{AppHandle, Emitter, Manager};
use tempfile::NamedTempFile;

pub enum Instance {
	Forwarded,
	Separate,
	Primary(File, TcpListener, [u8; 32]),
}

const TIMEOUT: Duration = Duration::from_secs(3);
const LIMIT: u64 = 256 * 1024;

pub fn connect(user: &Path, launch: &Launch) -> Result<Instance, String> {
	if launch.wait && launch.reuse_window { return Err("暂不支持同时指定 --wait 和 --reuse-window".into()); }
	if launch.wait { return Ok(Instance::Separate); }
	let startup: bool = launch.disable_gpu || launch.disable_extensions || launch.locale.is_some() || launch.proxy_server.is_some() || launch.no_proxy_server || launch.proxy_bypass_list.is_some() || launch.extensions_dir.is_some();
	let reuse: bool = launch.reuse_window || (!launch.new_window && !startup && launch.folder.is_none() && !launch.files.is_empty());
	let key: String = workspace_id(&user.canonicalize().map_err(|e| e.to_string())?);
	let dir = dirs::data_local_dir().ok_or("无法定位用户运行目录")?.join("cn.jwyxym.vscode/instances");
	fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
	}
	let lock: File = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(format!("{key}.lock"))).map_err(|e| e.to_string())?;
	let endpoint = dir.join(key);
	match lock.try_lock() {
		Ok(()) => {
			let server: TcpListener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
			let mut secret: [u8; 32] = [0; 32];
			getrandom::fill(&mut secret).map_err(|e| e.to_string())?;
			let mut file: NamedTempFile = NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
			let port: u16 = server.local_addr().map_err(|e| e.to_string())?.port();
			file.write_all(&port.to_le_bytes()).and_then(|_| file.write_all(&secret)).map_err(|e| e.to_string())?;
			file.persist(endpoint).map_err(|e| e.to_string())?;
			Ok(Instance::Primary(lock, server, secret))
		}
		Err(fs::TryLockError::WouldBlock) if !reuse => Ok(Instance::Separate),
		Err(fs::TryLockError::WouldBlock) => {
			if startup { return Err("已有窗口不能更换启动配置，请改用 -n".into()); }
			let bytes: Vec<u8> = fs::read(endpoint).map_err(|e| e.to_string())?;
			if bytes.len() != 34 { return Err("窗口还未就绪".into()); }
			let port: u16 = u16::from_le_bytes([bytes[0], bytes[1]]);
			let mut socket: TcpStream = TcpStream::connect_timeout(&SocketAddrV4::new(Ipv4Addr::LOCALHOST,port).into(),TIMEOUT).map_err(|e| e.to_string())?;
			socket.set_read_timeout(Some(Duration::from_secs(20))).map_err(|e| e.to_string())?;
			let request: Launch = Launch { files:launch.files.clone(), folder:launch.folder.clone(), diff:launch.diff, ..Launch::default() };
			socket.write_all(&bytes[2..]).map_err(|e| e.to_string())?;
			serde_json::to_writer(&socket,&request).map_err(|e| e.to_string())?;
			socket.shutdown(Shutdown::Write).map_err(|e| e.to_string())?;
			let mut answer: String = String::new();
			socket.take(4096).read_to_string(&mut answer).map_err(|e| e.to_string())?;
			if answer != "ok" { return Err(format!("无法复用窗口：{answer}")); }
			Ok(Instance::Forwarded)
		}
		Err(fs::TryLockError::Error(e)) => Err(e.to_string()),
	}
}

fn receive(app: &AppHandle, stream: &mut TcpStream, secret: &[u8;32]) -> Result<(), String> {
	stream.set_read_timeout(Some(TIMEOUT)).map_err(|e| e.to_string())?;
	let mut token: [u8;32] = [0;32];
	stream.read_exact(&mut token).map_err(|e| e.to_string())?;
	if token != *secret { return Err("Denied".into()); }
	let mut body: Vec<u8> = Vec::new();
	stream.take(LIMIT+1).read_to_end(&mut body).map_err(|e| e.to_string())?;
	if body.len() as u64 > LIMIT { return Err("启动参数过长".into()); }
	let incoming: Launch = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
	let window = app.get_webview_window("main").ok_or("窗口未就绪")?;
	let _ = window.unminimize();
	let _ = window.set_focus();
	if let Some(path) = &incoming.folder {
		Workspace::default().open(path.clone())?;
		if app.state::<Workspace>().root().as_ref().ok() != Some(path) {
			let pending = app.state::<Pending>();
			let mut next = pending.0.lock().map_err(|_| "窗口忙")?;
			if next.is_some() { return Err("正在切换工作区".into()); }
			*next = Some(incoming.clone());
			if let Err(e) = window.emit("desktop-launch",true) { *next = None; return Err(e.to_string()); }
			return Ok(());
		}
	}
	if !incoming.files.is_empty() {
		app.state::<Mutex<Launch>>().lock().map_err(|_| "窗口忙")?.merge_files(&incoming);
		window.emit("desktop-launch",false).map_err(|e| e.to_string())?;
	}
	Ok(())
}

pub fn serve(instance: Instance, app: AppHandle) -> io::Result<()> {
	if let Instance::Primary(lock, server, secret) = instance {
		thread::Builder::new().name("local-launch".into()).spawn(move || {
			let _lock: File = lock;
			for mut stream in server.incoming().flatten() {
				let response: String = receive(&app,&mut stream,&secret).err().unwrap_or_else(|| "ok".into());
				let _ = stream.write_all(response.as_bytes());
			}
		})?;
	}
	Ok(())
}
