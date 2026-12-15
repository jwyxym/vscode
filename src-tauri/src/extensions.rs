use crate::{cli::Launch, proxy::Network};
use reqwest::blocking::{Client, Response};
use serde_json::{Value, json};
use std::{
	collections::BTreeMap,
	fs::{self, File, Metadata, OpenOptions},
	io::{self, ErrorKind, Read, Seek, Write},
	path::{Component, Path, PathBuf},
};
use tauri::Url;
use tempfile::{Builder, TempDir};
use zip::{ZipArchive, read::ZipFile};

const MARKER: &str = ".tauri2-vscode-installed.json";
const MAX_ARCHIVE: u64 = 128 * 1024 * 1024;
const MAX_TOTAL: u64 = 512 * 1024 * 1024;
const MAX_FILE: u64 = 96 * 1024 * 1024;
const MAX_JSON: u64 = 2 * 1024 * 1024;
const BAD_PATH: &str = "扩展路径包含无效目录、符号链接或重解析点";
const BAD_ZIP: &str = "无效或不安全的 VSIX 文件";
const BAD_ID: &str = "扩展标识必须是 publisher.name";
const UNMANAGED: &str = "目标不是本程序安装的扩展，拒绝移动或覆盖";

fn error(e: io::Error) -> String { e.to_string() }

fn regular(meta: &Metadata) -> Result<(), String> {
	#[cfg(windows)]
	{
		use std::os::windows::fs::MetadataExt;
		if meta.file_attributes() & 0x400 != 0 { return Err(BAD_PATH.into()); }
	}
	if !meta.is_file() && !meta.is_dir() { return Err(BAD_PATH.into()); }
	Ok(())
}

fn metadata(path: &Path) -> Result<Option<Metadata>, String> {
	match fs::symlink_metadata(path) {
		Ok(meta) => { regular(&meta)?; Ok(Some(meta)) }
		Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
		Err(e) => Err(error(e)),
	}
}

fn directory(path: &Path, create: bool) -> Result<bool, String> {
	let mut current: PathBuf = PathBuf::new();
	for component in path.components() {
		if component == Component::ParentDir { return Err(BAD_PATH.into()); }
		current.push(component);
		if !matches!(component, Component::Normal(_)) { continue; }
		match metadata(&current)? {
			Some(meta) if meta.is_dir() => {}
			None if create => fs::create_dir(&current).map_err(error)?,
			None => return Ok(false),
			_ => return Err(BAD_PATH.into()),
		}
	}
	Ok(true)
}

fn safe_part(part: &str) -> bool {
	if part.is_empty() || part.len() > 255 || part.ends_with(['.', ' ']) || part.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) || part.chars().any(char::is_control) { return false; }
	let name: String = part.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
	!matches!(name.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$") &&
		!matches!(name.strip_prefix("COM").or_else(|| name.strip_prefix("LPT")), Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
}

fn identifier(input: &str) -> Result<String, String> {
	let (publisher, name): (&str, &str) = input.split_once('.').ok_or(BAD_ID)?;
	if !safe_part(input) || ![publisher, name].iter().all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')) { return Err(BAD_ID.into()); }
	Ok(input.to_ascii_lowercase())
}

fn read_json(file: &Path) -> Result<Value, String> {
	if !metadata(file)?.is_some_and(|m| m.is_file() && m.len() <= MAX_JSON) { return Err("扩展清单不存在或过大".into()); }
	let mut raw: String = String::new();
	File::open(file).map_err(error)?.take(MAX_JSON + 1).read_to_string(&mut raw).map_err(error)?;
	if raw.len() as u64 > MAX_JSON { return Err("扩展清单过大".into()); }
	serde_json::from_str(raw.trim_start_matches('\u{feff}')).map_err(|_| "扩展清单 JSON 无效".into())
}

fn manifest(folder: &Path) -> Result<(String, String), String> {
	if !directory(folder, false)? { return Err(BAD_PATH.into()); }
	let json: Value = read_json(&folder.join("package.json"))?;
	let publisher: &str = json["publisher"].as_str().ok_or(BAD_ID)?;
	let name: &str = json["name"].as_str().ok_or(BAD_ID)?;
	let id: String = identifier(&format!("{publisher}.{name}"))?;
	let version: &str = json["version"].as_str().filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))).ok_or("扩展版本号无效")?;
	Ok((id, version.to_owned()))
}

fn owner(container: &Path, id: &str) -> Result<String, String> {
	if !directory(container, false)? { return Err("未安装该扩展".into()); }
	let mark: Value = read_json(&container.join(MARKER)).map_err(|_| UNMANAGED)?;
	let (actual, version): (String, String) = manifest(&container.join("extension"))?;
	if actual != id || mark["format"] != 1 || mark["id"] != id || mark["version"] != version { return Err(UNMANAGED.into()); }
	Ok(version)
}

pub fn installed(dir: &Path) -> Result<Vec<PathBuf>, String> {
	let mut paths: Vec<PathBuf> = Vec::new();
	if !directory(dir, false)? { return Ok(paths); }
	for item in fs::read_dir(dir).map_err(error)? {
		let entry: fs::DirEntry = item.map_err(error)?;
		let Ok(name) = entry.file_name().into_string() else { continue };
		if identifier(&name).is_ok() && owner(&entry.path(), &name).is_ok() { paths.push(entry.path().join("extension")); }
	}
	paths.sort();
	Ok(paths)
}

fn extract(file: File, stage: &Path) -> Result<(), String> {
	let length: u64 = file.metadata().map_err(error)?.len();
	if length > MAX_ARCHIVE { return Err("VSIX 超过 128 MiB".into()); }
	let mut zip: ZipArchive<File> = ZipArchive::new(file).map_err(|_| BAD_ZIP)?;
	if zip.len() > 20000 { return Err(BAD_ZIP.into()); }
	let mut remaining: u64 = MAX_TOTAL;
	let mut ranges: BTreeMap<u64, u64> = BTreeMap::new();
	for index in 0..zip.len() {
		let mut entry: ZipFile<'_, File> = zip.by_index(index).map_err(|_| BAD_ZIP)?;
		// Reject overlapping compressed ranges without a quadratic scan of the archive.
		let start: u64 = entry.data_start();
		let end: u64 = start.checked_add(entry.compressed_size()).filter(|end| *end <= length).ok_or(BAD_ZIP)?;
		if start != end {
			if ranges.range(..end).next_back().is_some_and(|(_, previous)| *previous > start) { return Err(BAD_ZIP.into()); }
			ranges.insert(start, end);
		}
		let name: &str = entry.name();
		if !name.starts_with("extension/") { continue; }
		let clean: &str = name.strip_suffix('/').unwrap_or(name);
		let mode: u32 = entry.unix_mode().unwrap_or_default() & 0o170000;
		if entry.encrypted() || entry.is_symlink() || !matches!(mode, 0 | 0o100000 | 0o040000) || clean.len() > 2048 || clean.split('/').count() > 64 || !clean.split('/').all(safe_part) { return Err(BAD_ZIP.into()); }
		let path: PathBuf = stage.join(clean);
		if entry.is_dir() { directory(&path, true)?; continue; }
		let size: u64 = entry.size();
		if size > MAX_FILE || size > remaining || size > entry.compressed_size().saturating_mul(500).saturating_add(1024 * 1024) { return Err("VSIX 解压大小或压缩比超限".into()); }
		directory(path.parent().ok_or(BAD_PATH)?, true)?;
		let mut out: File = OpenOptions::new().write(true).create_new(true).open(&path).map_err(error)?;
		let copied: u64 = io::copy(&mut entry.by_ref().take(size + 1), &mut out).map_err(error)?;
		if copied != size { return Err(BAD_ZIP.into()); }
		remaining -= copied;
	}
	Ok(())
}

fn request(client: &Client, url: &str, limit: u64) -> Result<Response, String> {
	let response: Response = client.get(url).send().and_then(Response::error_for_status).map_err(|_| "Open VSX 下载失败，请检查扩展 ID、代理或网络")?;
	if response.content_length().is_some_and(|n| n > limit) { return Err("Open VSX 响应过大".into()); }
	Ok(response)
}

fn download(dir: &Path, id: &str, network: &Network) -> Result<File, String> {
	let client: Client = network.client()?;
	let url: String = format!("https://open-vsx.org/api/{}/latest", id.replace('.', "/"));
	let mut raw: Vec<u8> = Vec::new();
	request(&client, &url, MAX_JSON)?.take(MAX_JSON + 1).read_to_end(&mut raw).map_err(error)?;
	if raw.len() as u64 > MAX_JSON { return Err("Open VSX 响应过大".into()); }
	let data: Value = serde_json::from_slice(&raw).map_err(|_| "Open VSX 元数据无效")?;
	let link: Url = Url::parse(data["files"]["download"].as_str().ok_or("Open VSX 未提供 VSIX")?).map_err(|_| "Open VSX 下载地址无效")?;
	if link.origin().ascii_serialization() != "https://open-vsx.org" || !link.username().is_empty() || link.password().is_some() || !link.path().starts_with("/api/") { return Err("拒绝非 Open VSX 下载地址".into()); }
	let mut file: File = tempfile::tempfile_in(dir).map_err(error)?;
	let bytes: u64 = io::copy(&mut request(&client, link.as_str(), MAX_ARCHIVE)?.take(MAX_ARCHIVE + 1), &mut file).map_err(error)?;
	if bytes > MAX_ARCHIVE { return Err("VSIX 超过 128 MiB".into()); }
	file.rewind().map_err(error)?;
	Ok(file)
}

// Never recursively delete an existing directory. Keep replacements and removals
// on the same volume, outside installed(), even if a user added their own files.
fn recycle(dir: &Path, id: &str) -> Result<PathBuf, String> {
	let old: PathBuf = dir.join(id);
	owner(&old, id)?;
	let trash: PathBuf = dir.join(".tauri2-vscode-trash");
	directory(&trash, true)?;
	let slot: TempDir = Builder::new().prefix("removed-").tempdir_in(trash).map_err(error)?;
	let target: PathBuf = slot.keep().join(id);
	fs::rename(&old, &target).map_err(error)?;
	Ok(target)
}

fn install(dir: &Path, input: &str, network: &Network) -> Result<(), String> {
	directory(dir, true)?;
	let path: &Path = Path::new(input);
	let local: bool = path.extension().is_some_and(|s| s.eq_ignore_ascii_case("vsix"));
	let expected: Option<String> = if local { None } else { Some(identifier(input)?) };
	let file: File = if let Some(id) = &expected { download(dir, id, network)? } else {
		if !metadata(path)?.is_some_and(|m| m.is_file()) { return Err(BAD_PATH.into()); }
		File::open(path).map_err(error)?
	};
	let stage: TempDir = Builder::new().prefix(".install-").tempdir_in(dir).map_err(error)?;
	extract(file, stage.path())?;
	let (id, version): (String, String) = manifest(&stage.path().join("extension"))?;
	if expected.as_ref().is_some_and(|name| name != &id) { return Err("VSIX 与请求的扩展 ID 不一致".into()); }
	let mut marker: File = File::create_new(stage.path().join(MARKER)).map_err(error)?;
	marker.write_all(json!({"format":1,"id":id,"version":version}).to_string().as_bytes()).map_err(error)?;
	drop(marker);
	let target: PathBuf = dir.join(&id);
	let previous: Option<PathBuf> = if metadata(&target)?.is_some() { Some(recycle(dir, &id)?) } else { None };
	if let Err(e) = fs::rename(stage.path(), &target) {
		if let Some(old) = previous { if matches!(metadata(&target), Ok(None)) { let _ = fs::rename(old, &target); } }
		return Err(error(e));
	}
	let _ = stage.keep();
	println!("已安装 {id}@{version}");
	Ok(())
}

pub fn manage(dir: &Path, launch: &Launch, network: &Network) -> Result<(), String> {
	if let Some(input) = &launch.install_extension { install(dir, input, network)?; }
	if let Some(input) = &launch.uninstall_extension {
		let id: String = identifier(input)?;
		let backup: PathBuf = recycle(dir, &id)?;
		println!("已卸载 {id}，备份位于 {}", backup.display());
	}
	if launch.list_extensions {
		for folder in installed(dir)? {
			let (id, version): (String, String) = manifest(&folder)?;
			if launch.show_versions { println!("{id}@{version}"); } else { println!("{id}"); }
		}
	}
	Ok(())
}
