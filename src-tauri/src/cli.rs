use crate::workspace::{self, workspace_id};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
	collections::{HashMap, VecDeque},
	env,
	path::PathBuf,
	sync::{Mutex, MutexGuard},
};
use tauri::State;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LaunchFile {
	pub path: PathBuf,
	pub line: Option<u32>,
	pub column: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Launch {
	pub folder: Option<PathBuf>,
	pub files: Vec<LaunchFile>,
	pub diff: bool,
	pub user_data_dir: Option<PathBuf>,
	pub extensions_dir: Option<PathBuf>,
	pub new_window: bool,
	pub reuse_window: bool,
	pub wait: bool,
	pub proxy_server: Option<String>,
	pub no_proxy_server: bool,
	pub proxy_bypass_list: Option<String>,
	pub disable_gpu: bool,
	pub locale: Option<String>,
	pub disable_extensions: bool,
	pub install_extension: Option<String>,
	pub uninstall_extension: Option<String>,
	pub list_extensions: bool,
	pub show_versions: bool,
	pub help: bool,
	pub version: bool,
	// Never import permissions or queued commands from serialized input.
	#[serde(skip)]
	pub grants: HashMap<String, PathBuf>,
	#[serde(skip)]
	pub queued: VecDeque<(Vec<LaunchFile>, bool, bool)>,
}

impl Launch {
	pub fn merge_files(&mut self, incoming: &Launch) {
		if !self.files.is_empty() {
			self.queued.push_back((std::mem::take(&mut self.files), self.diff, self.wait));
		}
		self.files.clone_from(&incoming.files);
		self.diff = incoming.diff;
		self.wait = incoming.wait;
	}
}

fn number(value: &str) -> Result<u32, String> {
	value.parse::<u32>().ok().filter(|n| *n > 0).ok_or_else(|| format!("行号和列号必须为正整数：{value}"))
}

fn location(input: &str) -> Result<(&str, Option<u32>, Option<u32>), String> {
	let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
	let Some((base, last)) = input.rsplit_once(':').filter(|(_, n)| digits(n)) else {
		return Ok((input, None, None));
	};
	if let Some((path, line)) = base.rsplit_once(':').filter(|(_, n)| digits(n)) {
		return Ok((path, Some(number(line)?), Some(number(last)?)));
	}
	Ok((base, Some(number(last)?), None))
}

pub fn help() -> &'static str {
	r#"用法: code [选项] [目录] [文件 ...]
  code .                         打开当前目录（支持 ..、相对和绝对路径）
  -g, --goto 文件:行[:列]        打开文件并定位，行列从 1 开始
  -d, --diff 左文件 右文件       对比两个已有文件
  -n, --new-window               新建窗口
  -r, --reuse-window             复用窗口
  -w, --wait                     等待文件关闭
  --user-data-dir 路径           指定用户数据目录
  --extensions-dir 路径          指定扩展目录
  --install-extension ID或VSIX   安装扩展
  --uninstall-extension ID       卸载扩展
  --list-extensions              列出扩展
  --show-versions                列出扩展版本
  --disable-extensions           禁用扩展
  --locale 语言                  指定语言
  --disable-gpu                  禁用硬件加速
  --proxy-server 地址            指定代理
  --proxy-bypass-list 列表       指定代理绕过规则
  --no-proxy-server              禁用代理
  -v, --version                  显示版本
  -h, --help                     显示帮助
  --                             后续参数均作为路径处理"#
}

pub fn parse() -> Result<Launch, String> {
	let cwd: PathBuf = env::current_dir().map_err(|e| e.to_string())?;
	let mut launch: Launch = Launch::default();
	let mut args = env::args_os().skip(1).map(|arg| arg.into_string().map_err(|_| "启动参数必须为 Unicode".to_owned()));
	let mut positional: Vec<String> = Vec::new();
	let mut literal: bool = false;
	let mut goto: bool = false;
	while let Some(raw) = args.next() {
		let raw: String = raw?;
		if literal || !raw.starts_with('-') { positional.push(raw); continue; }
		if raw == "--" { literal = true; continue; }
		let (flag, inline): (&str, Option<&str>) = raw.split_once('=').map_or((raw.as_str(), None), |(k, v)| (k, Some(v)));
		let mut value = || -> Result<String, String> {
			let v: Option<String> = match inline {
				Some(v) => Some(v.to_owned()),
				None => args.next().transpose()?.filter(|s| !s.starts_with('-')),
			};
			v.filter(|s| !s.is_empty()).ok_or_else(|| format!("{flag} 缺少参数"))
		};
		match flag {
			"--user-data-dir" => launch.user_data_dir = Some(cwd.join(value()?)),
			"--extensions-dir" => launch.extensions_dir = Some(cwd.join(value()?)),
			"--locale" => launch.locale = Some(value()?),
			"--proxy-server" => launch.proxy_server = Some(value()?),
			"--proxy-bypass-list" => launch.proxy_bypass_list = Some(value()?),
			"--uninstall-extension" => launch.uninstall_extension = Some(value()?),
			"--install-extension" => {
				let spec: String = value()?;
				launch.install_extension = Some(if spec.to_ascii_lowercase().ends_with(".vsix") {
					cwd.join(spec).to_string_lossy().into_owned()
				} else { spec });
			}
			_ if inline.is_some() => return Err(format!("不支持的启动参数：{flag}")),
			"--list-extensions" => launch.list_extensions = true,
			"--show-versions" => launch.show_versions = true,
			"--disable-extensions" => launch.disable_extensions = true,
			"--disable-gpu" => launch.disable_gpu = true,
			"--no-proxy-server" => launch.no_proxy_server = true,
			"-n" | "--new-window" => launch.new_window = true,
			"-r" | "--reuse-window" => launch.reuse_window = true,
			"-w" | "--wait" => launch.wait = true,
			"-d" | "--diff" => launch.diff = true,
			"-g" | "--goto" => goto = true,
			"-v" | "--version" => launch.version = true,
			"-h" | "--help" => launch.help = true,
			_ if cfg!(target_os = "macos") && flag.starts_with("-psn_") => {}
			_ => return Err(format!("未知启动参数：{flag}")),
		}
	}
	if launch.help || launch.version { return Ok(launch); }
	if launch.new_window && launch.reuse_window { return Err("不能同时指定 -n 和 -r".into()); }
	if launch.no_proxy_server && launch.proxy_server.is_some() { return Err("代理参数冲突".into()); }
	for item in &positional {
		let (path, line, column): (&str, Option<u32>, Option<u32>) = if goto { location(item)? } else { (item.as_str(), None, None) };
		if path.is_empty() { return Err("路径不能为空".into()); }
		let absolute: PathBuf = cwd.join(path);
		let resolved: PathBuf = absolute.canonicalize().map_err(|e| format!("{path}: {e}"))?;
		if resolved.is_dir() {
			if line.is_some() || launch.folder.is_some() || launch.diff { return Err(format!("不能在此处打开目录：{path}")); }
			launch.folder = Some(resolved);
		} else {
			if absolute.symlink_metadata().map_err(|e| e.to_string())?.file_type().is_symlink() { return Err(format!("不支持符号链接：{path}")); }
			workspace::check_launch_file(&resolved)?;
			launch.files.push(LaunchFile { path:resolved, line, column });
		}
	}
	if launch.diff && launch.files.len() != 2 { return Err("-d 需要两个文件".into()); }
	if goto && launch.files.is_empty() { return Err("-g 需要文件路径[:行[:列]]".into()); }
	Ok(launch)
}

#[tauri::command]
pub fn launch_files(state: State<'_, Mutex<Launch>>) -> Result<Value, String> {
	let mut launch: MutexGuard<'_, Launch> = state.lock().map_err(|_| "Unavailable")?;
	let (files, diff, wait): (Vec<LaunchFile>, bool, bool) = if let Some(batch) = launch.queued.pop_front() {
		batch
	} else {
		(std::mem::take(&mut launch.files), launch.diff, launch.wait)
	};
	let mut resources: Vec<Value> = Vec::new();
	for file in files {
		let id: String = workspace_id(&file.path);
		let name: &str = file.path.file_name().and_then(|s| s.to_str()).ok_or("Invalid file name")?;
		resources.push(json!({"id":id,"name":name,"line":file.line,"column":file.column}));
		launch.grants.insert(id, file.path);
	}
	Ok(json!({"files":resources,"diff":diff,"wait":wait,"more":!launch.files.is_empty() || !launch.queued.is_empty()}))
}

#[tauri::command]
pub async fn launch_file_call(state: State<'_, Mutex<Launch>>, id: String, name: String, op: String, data: Option<String>) -> Result<Value, String> {
	let path: PathBuf = state.lock().map_err(|_| "Unavailable")?.grants.get(&id).cloned().ok_or("NoPermissions")?;
	if path.file_name().and_then(|s| s.to_str()) != Some(name.as_str()) { return Err("NoPermissions".into()); }
	tauri::async_runtime::spawn_blocking(move || workspace::launch_file(&path, &op, data.as_deref()))
		.await.map_err(|_| "Unavailable: file worker stopped".to_owned())?
}
