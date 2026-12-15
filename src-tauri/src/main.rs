#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cli;
mod extensions;
mod instance;
mod proxy;
mod services;
mod workspace;

use std::{
	io::Write,
	path::PathBuf,
	process::{Child, Command, Output, Stdio},
	sync::Mutex,
};
use rfd::{AsyncFileDialog, FileHandle};
use serde_json::{Value, json};
use services::Watch;
use tauri::{AppHandle, Manager, State, WebviewWindow, WebviewWindowBuilder};
use workspace::Workspace;

#[derive(Default)]
struct Pending(Mutex<Option<cli::Launch>>);

struct Startup(Value);

#[tauri::command]
fn startup(state: State<'_, Startup>) -> Value { state.0.clone() }

#[tauri::command]
fn cancel_folder(pending: State<'_, Pending>) -> Result<(), String> {
	pending.0.lock().map_err(|_| "pending folder")?.take();
	Ok(())
}

#[tauri::command]
fn current_folder(app: AppHandle, state: State<'_, Workspace>, watch: State<'_, Watch>, pending: State<'_, Pending>) -> Result<Option<Value>, String> {
	let mut warning: Option<String> = None;
	if let Some(next) = pending.0.lock().map_err(|_| "pending folder")?.take() {
		state.open(next.folder.clone().ok_or("missing folder")?)?;
		if !next.files.is_empty() { app.state::<Mutex<cli::Launch>>().lock().map_err(|_| "pending files")?.merge_files(&next); }
		warning = watch.start(&app, state.root()?).err();
	}
	let Ok(root): Result<PathBuf, String> = state.root() else { return Ok(None) };
	let name: &str = root.file_name().and_then(|s| s.to_str()).unwrap_or("Workspace");
	let id: String = workspace::workspace_id(&root);
	Ok(Some(json!({"name":name,"id":id,"warning":warning})))
}

#[tauri::command]
async fn choose_folder(pending: State<'_, Pending>) -> Result<bool, String> {
	let Some(folder): Option<FileHandle> = AsyncFileDialog::new().set_title("打开工作区").pick_folder().await else { return Ok(false) };
	let path: PathBuf = folder.path().to_path_buf();
	Workspace::default().open(path.clone())?;
	*pending.0.lock().map_err(|_| "pending folder")? = Some(cli::Launch { folder:Some(path), ..Default::default() });
	Ok(true)
}

#[tauri::command]
fn zoom(window: WebviewWindow, level: i32) -> Result<(), String> {
	window.set_zoom(1.2_f64.powi(level.clamp(-5, 6))).map_err(|e| e.to_string())
}

// Only a fixed parser runs. Source is data on stdin, never a shell argument or module.
#[tauri::command]
async fn analyze(app: AppHandle, source: String, language: String) -> Result<Value, String> {
	if source.len() > 2 * 1024 * 1024 { return Err("分析限制为 2 MiB".into()); }
	let dir: PathBuf = app.path().resource_dir().map_err(|e| e.to_string())?;
	tauri::async_runtime::spawn_blocking(move || -> Result<Value, String> {
		let mut cmd: Command = Command::new(dir.join(if cfg!(windows) { "bun.exe" } else { "bun" }));
		#[cfg(windows)]
		{
			use std::os::windows::process::CommandExt;
			cmd.creation_flags(0x08000000);
		}
		let loader: &str = match language.as_str() { "js" => "js", "jsx" => "jsx", "tsx" => "tsx", _ => "ts" };
		app.state::<proxy::Network>().apply_command(&mut cmd);
		let mut child: Child = cmd.current_dir(&dir).env_remove("BUN_OPTIONS").env_remove("NODE_OPTIONS")
			.env("EDITOR_LOADER", loader).args(["--no-env-file", "-e", include_str!("analyze.js")])
			.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
		let sent: std::io::Result<()> = child.stdin.take().ok_or("Bun stdin")?.write_all(source.as_bytes());
		let out: Output = child.wait_with_output().map_err(|e| e.to_string())?;
		if !out.status.success() { return Err(String::from_utf8_lossy(&out.stderr).chars().take(600).collect()); }
		sent.map_err(|e| e.to_string())?;
		serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())
	}).await.map_err(|e| e.to_string())?
}

fn main() {
	#[cfg(all(windows, not(debug_assertions)))]
	{
		use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
		// GUI subsystems do not automatically inherit their launching console.
		unsafe { AttachConsole(ATTACH_PARENT_PROCESS); }
	}
	if let Err(message) = run() {
		eprintln!("code: {message}");
		if std::env::args_os().len() == 1 {
			rfd::MessageDialog::new().set_title("VS Code").set_description(&message).set_level(rfd::MessageLevel::Error).show();
		}
		std::process::exit(1);
	}
}

fn run() -> Result<(), String> {
	let launch: cli::Launch = cli::parse()?;
	if launch.help { println!("{}", cli::help()); return Ok(()); }
	let context: tauri::Context<tauri::Wry> = tauri::generate_context!();
	if launch.version { println!("{}\n{}", context.package_info().version, std::env::consts::ARCH); return Ok(()); }
	#[cfg(windows)]
	let base: PathBuf = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name("data");
	#[cfg(not(windows))]
	let base: PathBuf = dirs::data_local_dir().ok_or("无法获取用户目录")?.join(&context.config().identifier).join("data");
	let user: PathBuf = launch.user_data_dir.clone().unwrap_or_else(|| base.join("user-data"));
	let dir: PathBuf = launch.extensions_dir.clone().unwrap_or_else(|| base.join("extensions"));
	let data: &PathBuf = launch.user_data_dir.as_ref().unwrap_or(&base);
	let browser: PathBuf = data.join("WebView2");
	let management: bool = launch.install_extension.is_some() || launch.uninstall_extension.is_some() || launch.list_extensions;
	if management {
		return extensions::manage(&dir, &launch, &proxy::load(&user, &launch)?);
	}
	let profile: workspace::Profile = workspace::Profile::prepare(data, &user, &browser, &dir)?;
	let instance: instance::Instance = instance::connect(&user,&launch)?;
	if matches!(instance,instance::Instance::Forwarded) { return Ok(()); }
	let network: proxy::Network = proxy::load(&user,&launch)?;
	let locale: String = network.locale.as_deref().unwrap_or("zh-cn").replace('_',"-").to_ascii_lowercase();
	if !(locale == "en" || locale.starts_with("en-") || matches!(locale.as_str(),"zh"|"zh-cn"|"zh-hans")) { return Err("当前仅内置 zh-cn 和 en 语言包".into()); }
	let installed: Vec<PathBuf> = if launch.disable_extensions { Vec::new() } else { extensions::installed(&dir)? };
	let initial: Startup = Startup(json!({"english":locale.starts_with("en"),"disableExtensions":launch.disable_extensions,"extensions":installed.iter().map(|path| workspace::workspace_id(path)).collect::<Vec<String>>()}));
	let pending: Pending = Pending(Mutex::new(launch.folder.as_ref().map(|folder| cli::Launch {folder:Some(folder.clone()),..Default::default()})));
	tauri::Builder::default()
		.manage(workspace::LocalExtensions(installed))
		.manage(profile).manage(initial).manage(Mutex::new(launch))
		.plugin(tauri::plugin::Builder::<tauri::Wry, ()>::new("navigation")
			.on_navigation(|_, url| matches!((url.scheme(), url.host_str()),
				("http" | "https", Some("tauri.localhost")) | ("tauri", Some("localhost")) | ("about", None)))
			.build())
		.manage(services::Searches::default())
		.manage(Workspace::default()).manage(Watch::default()).manage(pending)
		.setup(move |app| {
			let builder = WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?.data_directory(browser);
			let builder = network.apply(builder);
			app.manage(network);
			builder.build()?;
			instance::serve(instance,app.handle().clone())?;
			Ok(())
		})
		.invoke_handler(tauri::generate_handler![startup, cancel_folder, workspace::extension_file, cli::launch_files, cli::launch_file_call, workspace::profile_call, current_folder, choose_folder, workspace::fs_call, services::search, services::cancel_search, zoom, analyze])
		.run(context).map_err(|e| e.to_string())
}
