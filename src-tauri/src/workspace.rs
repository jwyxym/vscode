use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub fn workspace_id(path: &Path) -> String {
	format!("{:x}", Sha256::digest(path.to_string_lossy().as_bytes()))
}
use std::{
	fs::{self, File, Metadata, OpenOptions},
	io::{self, Error, ErrorKind, Read, Write},
	path::{Component, Path, PathBuf},
	sync::{Arc, Mutex, MutexGuard},
	time::{SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

#[derive(Default, Clone)]
pub struct Workspace {
	// Keep selection changes and filesystem transactions mutually exclusive.
	selected: Arc<Mutex<Option<PathBuf>>>,
}

const DENIED: &str = "NoPermissions";

fn failure(error: Error) -> String {
	let code: &str = match error.kind() {
		ErrorKind::NotFound => "FileNotFound",
		ErrorKind::AlreadyExists => "FileExists",
		ErrorKind::NotADirectory => "FileNotADirectory",
		ErrorKind::IsADirectory => "FileIsADirectory",
		ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => DENIED,
		ErrorKind::WouldBlock | ErrorKind::TimedOut => "Unavailable",
		_ => "Unknown",
	};
	format!("{code}: {error}")
}

fn valid_name(name: &str) -> bool {
	if name.is_empty() || name.ends_with(['.', ' ']) || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) || name.chars().any(char::is_control) {
		return false;
	}
	// Device aliases are reserved even with extensions, spaces before a dot,
	// or a superscript port number. A colon would also select an NTFS stream.
	let stem: String = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
	if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$") {
		return false;
	}
	!matches!(stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")), Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
}

fn kind(meta: &Metadata) -> Result<u8, String> {
	#[cfg(windows)]
	{
		use std::os::windows::fs::MetadataExt;
		if meta.file_attributes() & 0x400 != 0 {
			return Err(DENIED.into());
		}
	}
	if meta.is_file() {
		Ok(1)
	} else if meta.is_dir() {
		Ok(2)
	} else {
		Err(DENIED.into())
	}
}

fn checked(path: &Path) -> Result<Option<Metadata>, String> {
	match fs::symlink_metadata(path) {
		Ok(meta) => {
			kind(&meta)?;
			Ok(Some(meta))
		}
		Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
		Err(error) => Err(failure(error)),
	}
}

fn existing(path: &Path) -> Result<Metadata, String> {
	checked(path)?.ok_or_else(|| "FileNotFound".into())
}

// Keep Windows ancestors open without delete sharing while a command uses them.
// OPEN_REPARSE_POINT inspects the object itself instead of following a junction.
#[derive(Default)]
struct Guards {
	#[cfg(windows)]
	dirs: Vec<File>,
}

impl Guards {
	fn pin(&mut self, path: &Path) -> Result<(), String> {
		#[cfg(windows)]
		let meta: Metadata = {
			use std::os::windows::fs::OpenOptionsExt;
			let directory: File = OpenOptions::new()
				.access_mode(0x81) // FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES
				// Windows needs write sharing on the parent to replace an existing file.
				// Keep FILE_SHARE_DELETE disabled so the pinned directory cannot be moved.
				.share_mode(0x01 | 0x02) // FILE_SHARE_READ | FILE_SHARE_WRITE
				.custom_flags(0x02000000 | 0x00200000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
				.open(path).map_err(failure)?;
			let info: Metadata = directory.metadata().map_err(failure)?;
			self.dirs.push(directory);
			info
		};
		#[cfg(not(windows))]
		let meta: Metadata = existing(path)?;
		if kind(&meta)? != 2 {
			return Err("FileNotADirectory".into());
		}
		Ok(())
	}

	fn root(path: &Path) -> Result<Self, String> {
		if !path.is_absolute() {
			return Err(DENIED.into());
		}
		#[cfg(windows)]
		{
			use std::path::Prefix;
			let Some(Component::Prefix(prefix)) = path.components().next() else { return Err(DENIED.into()) };
			if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
				return Err(DENIED.into());
			}
		}
		let mut guards: Self = Self::default();
		for component in path.components() {
			match component {
				Component::Prefix(_) | Component::RootDir => {}
				Component::Normal(name) if name.to_str().is_some_and(valid_name) => {}
				_ => return Err(DENIED.into()),
			}
		}
		let chain: Vec<&Path> = path.ancestors().collect();
		for directory in chain.into_iter().rev().skip(1) {
			guards.pin(directory)?;
		}
		Ok(guards)
	}

	fn resolve(&mut self, root: &Path, relative: &str, make_parents: bool) -> Result<PathBuf, String> {
		if relative.is_empty() || relative == "." {
			return Ok(root.to_owned());
		}
		let names: Vec<&str> = relative.split(['/', '\\']).collect();
		if !names.iter().all(|name: &&str| valid_name(name)) {
			return Err(DENIED.into());
		}
		let mut path: PathBuf = root.to_owned();
		for (index, name) in names.iter().enumerate() {
			path.push(name);
			let info: Option<Metadata> = checked(&path)?;
			if index + 1 < names.len() {
				if make_parents && info.is_none() {
					fs::create_dir(&path).map_err(failure)?;
				}
				self.pin(&path)?;
			}
		}
		Ok(path)
	}
}

impl Workspace {
	pub fn open(&self, path: PathBuf) -> Result<String, String> {
		let _guards: Guards = Guards::root(&path)?;
		let root: PathBuf = path.canonicalize().map_err(failure)?;
		if kind(&existing(&root)?)? != 2 { return Err("FileNotADirectory".into()); }
		let _canonical: Guards = Guards::root(&root)?;
		let name: String = root.file_name().and_then(|name| name.to_str()).unwrap_or("Workspace").to_owned();
		*self.selected.lock().map_err(|_| "Unavailable")? = Some(root);
		Ok(name)
	}

	pub fn root(&self) -> Result<PathBuf, String> {
		self.selected.lock().map_err(|_| "Unavailable")?.clone().ok_or_else(|| "Unavailable: no workspace".into())
	}
}

fn millis(time: io::Result<SystemTime>) -> u64 {
	time.ok().and_then(|value: SystemTime| value.duration_since(UNIX_EPOCH).ok()).map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn reader(path: &Path) -> Result<File, String> {
	if existing(path)?.is_dir() {
		return Err("FileIsADirectory".into());
	}
	let mut options: OpenOptions = OpenOptions::new();
	options.read(true);
	#[cfg(windows)]
	{
		use std::os::windows::fs::OpenOptionsExt;
		options.custom_flags(0x00200000);
	}
	let file: File = options.open(path).map_err(failure)?;
	kind(&file.metadata().map_err(failure)?)?;
	Ok(file)
}

// Never truncate a live file. A failed decode, short write or failed sync leaves
// the old contents intact. Replacing rather than truncating also isolates hard links.
fn publish(path: &Path, overwrite: bool, source: &mut impl Read) -> Result<(), String> {
	let old: Option<Metadata> = checked(path)?;
	if let Some(meta) = old.as_ref() {
		if !overwrite { return Err("FileExists".into()); }
		if meta.is_dir() { return Err("FileIsADirectory".into()); }
		if meta.permissions().readonly() { return Err(DENIED.into()); }
	}
	let mut temp: NamedTempFile = NamedTempFile::new_in(path.parent().ok_or(DENIED)?).map_err(failure)?;
	io::copy(source, &mut temp).map_err(failure)?;
	temp.flush().map_err(failure)?;
	if let Some(meta) = old {
		temp.as_file().set_permissions(meta.permissions()).map_err(failure)?;
	}
	temp.as_file().sync_all().map_err(failure)?;
	if overwrite {
		temp.persist(path)
	} else {
		temp.persist_noclobber(path)
	}.map_err(|error| failure(error.error))?;
	Ok(())
}

fn children(path: &Path, listing: bool) -> Result<Vec<(String, u8)>, String> {
	let mut entries: Vec<(String, u8)> = Vec::new();
	for item in fs::read_dir(path).map_err(failure)? {
		let item: fs::DirEntry = item.map_err(failure)?;
		let name: String = match item.file_name().into_string() {
			Ok(name) if valid_name(&name) => name,
			_ if listing => continue,
			_ => return Err(DENIED.into()),
		};
		match checked(&item.path()) {
			Ok(Some(meta)) => entries.push((name, kind(&meta)?)),
			Ok(None) => continue,
			Err(error) if listing && error == DENIED => continue,
			Err(error) => return Err(error),
		}
	}
	Ok(entries)
}

fn copy_entry(from: &Path, to: &Path, overwrite: bool, depth: usize) -> Result<(), String> {
	if depth > 128 { return Err("Unavailable: directory too deep".into()); }
	if existing(from)?.is_file() {
		return publish(to, overwrite, &mut reader(from)?);
	}
	let mut guards: Guards = Guards::default();
	guards.pin(from)?;
	if checked(to)?.is_some() { return Err("FileExists".into()); }
	fs::create_dir(to).map_err(failure)?;
	guards.pin(to)?;
	for (name, _) in children(from, false)? {
		copy_entry(&from.join(&name), &to.join(&name), false, depth + 1)?;
	}
	Ok(())
}

fn remove_tree(path: &Path, depth: usize) -> Result<(), String> {
	if depth > 128 { return Err("Unavailable: directory too deep".into()); }
	if existing(path)?.is_file() {
		return fs::remove_file(path).map_err(failure);
	}
	let mut guards: Guards = Guards::default();
	guards.pin(path)?;
	for (name, _) in children(path, false)? {
		remove_tree(&path.join(name), depth + 1)?;
	}
	drop(guards);
	fs::remove_dir(path).map_err(failure)
}

fn dispatch(root: &Path, op: &str, relative: &str, target: Option<&str>, data: Option<&str>) -> Result<Value, String> {
	let mut guards: Guards = Guards::root(root)?;
	let path: PathBuf = guards.resolve(root, relative, op == "mkdir")?;
	if path == root && !matches!(op, "stat" | "list" | "read") {
		return Err(DENIED.into());
	}
	match op {
		"stat" => {
			let meta: Metadata = existing(&path)?;
			return Ok(json!({"type": kind(&meta)?, "mtime": millis(meta.modified()), "ctime": millis(meta.created()), "size": meta.len()}));
		}
		"list" => {
			guards.pin(&path)?;
			return Ok(json!(children(&path, true)?));
		}
		"read" => {
			let mut bytes: Vec<u8> = Vec::new();
			reader(&path)?.read_to_end(&mut bytes).map_err(failure)?;
			return Ok(Value::String(STANDARD.encode(bytes)));
		}
		"write" | "update" | "createData" => {
			if op == "update" { existing(&path)?; }
			let bytes: Vec<u8> = STANDARD.decode(data.ok_or("Unknown: missing data")?).map_err(|_| "Unknown: invalid base64")?;
			publish(&path, op != "createData", &mut bytes.as_slice())?;
		}
		"create" => publish(&path, false, &mut io::empty())?,
		"mkdir" => fs::create_dir(&path).map_err(failure)?,
		"remove" => {
			if existing(&path)?.is_dir() {
				fs::remove_dir(&path).map_err(failure)?;
			} else {
				fs::remove_file(&path).map_err(failure)?;
			}
		}
		"removeTree" => remove_tree(&path, 0)?,
		"rename" | "copy" => {
			let destination: PathBuf = guards.resolve(root, target.ok_or("Unknown: missing target")?, false)?;
			if destination == root { return Err(DENIED.into()); }
			let overwrite: bool = data == Some("overwrite");
			let source: Metadata = existing(&path)?;
			if source.is_dir() {
				let parent: PathBuf = destination.parent().ok_or(DENIED)?.canonicalize().map_err(failure)?;
				if parent.starts_with(path.canonicalize().map_err(failure)?) { return Err(DENIED.into()); }
			}
			if op == "copy" {
				copy_entry(&path, &destination, overwrite, 0)?;
			} else {
				if !overwrite && checked(&destination)?.is_some() { return Err("FileExists".into()); }
				fs::rename(&path, &destination).map_err(failure)?;
			}
		}
		_ => return Err("Unknown: unsupported operation".into()),
	}
	Ok(Value::Null)
}

// Isolate the Workbench's vscode-userdata: namespace from the browser profile and the executable.
pub struct Profile(Workspace, PathBuf);

impl Profile {
	pub fn data_dir(&self) -> Option<PathBuf> {
		Some(self.1.clone())
	}

	pub fn prepare(data: &Path, user: &Path, browser: &Path, extensions: &Path) -> Result<Self, String> {
		for path in [user, browser, extensions, &user.join("User"), &user.join("User/snippets")] {
			for dir in path.ancestors().collect::<Vec<&Path>>().into_iter().rev().skip(1) {
				if checked(dir)?.is_none() { fs::create_dir(dir).or_else(|e| if e.kind() == ErrorKind::AlreadyExists { Ok(()) } else { Err(e) }).map_err(failure)?; }
			}
			let _guards: Guards = Guards::root(path)?;
			drop(NamedTempFile::new_in(path).map_err(failure)?);
		}
		let profile: Workspace = Workspace::default();
		profile.open(user.to_owned())?;
		let root: PathBuf = profile.root()?;
		for (name, contents) in [("User/settings.json", "{}\n"), ("User/keybindings.json", "[]\n")] {
			let path: PathBuf = Guards::root(&root)?.resolve(&root, name, false)?;
			if checked(&path)?.is_none() { publish(&path, false, &mut contents.as_bytes())?; }
		}
		Ok(Self(profile, data.to_owned()))
	}
}

pub struct LocalExtensions(pub Vec<PathBuf>);

#[tauri::command]
pub async fn extension_file(state: tauri::State<'_, LocalExtensions>, id: String, path: String, op: String) -> Result<Value, String> {
	if !matches!(op.as_str(), "read" | "stat" | "list") { return Err(DENIED.into()); }
	let root: PathBuf = state.0.iter().find(|folder| workspace_id(folder) == id).ok_or(DENIED)?.clone();
	tauri::async_runtime::spawn_blocking(move || dispatch(&root, &op, &path, None, None)).await.map_err(|_| "Unavailable")?
}

#[tauri::command]
pub async fn profile_call(state: tauri::State<'_, Profile>, op: String, path: String, target: Option<String>, data: Option<String>) -> Result<Value, String> {
	// An explicit --user-data-dir may also contain browser state. Never expose it as workspace data.
	let protected = |value: &str| value.split(['/', '\\']).next().is_some_and(|first| first.eq_ignore_ascii_case("WebView2"));
	if protected(&path) || target.as_deref().is_some_and(protected) { return Err(DENIED.into()); }
	let profile: Workspace = state.0.clone();
	tauri::async_runtime::spawn_blocking(move || -> Result<Value, String> {
		let selected: MutexGuard<'_, Option<PathBuf>> = profile.selected.lock().map_err(|_| "Unavailable")?;
		let root: &Path = selected.as_deref().ok_or("Unavailable: no profile")?;
		dispatch(root, &op, &path, target.as_deref(), data.as_deref())
	}).await.map_err(|_| "Unavailable: profile worker stopped")?
}

#[tauri::command]
pub async fn fs_call(state: tauri::State<'_, Workspace>, id: String, op: String, path: String, target: Option<String>, data: Option<String>) -> Result<Value, String> {
	let workspace: Workspace = state.inner().clone();
	tauri::async_runtime::spawn_blocking(move || -> Result<Value, String> {
		let selected: MutexGuard<'_, Option<PathBuf>> = workspace.selected.lock().map_err(|_| "Unavailable")?;
		let root: &Path = selected.as_deref().ok_or("Unavailable: no workspace")?;
		if workspace_id(root) != id { return Err("Unavailable: workspace changed".into()); }
		dispatch(root, &op, &path, target.as_deref(), data.as_deref())
	}).await.map_err(|_| "Unavailable: filesystem worker stopped")?
}

// Only an explicit, existing regular file can be opened outside the workspace.
// The caller supplies no relative path, destination or parent directory.
pub fn check_launch_file(path: &Path) -> Result<(), String> {
	let parent: &Path = path.parent().ok_or(DENIED)?;
	let _guards: Guards = Guards::root(parent)?;
	if !path.file_name().and_then(|s| s.to_str()).is_some_and(valid_name) || !existing(path)?.is_file() {
		return Err(DENIED.into());
	}
	Ok(())
}

pub fn launch_file(path: &Path, op: &str, data: Option<&str>) -> Result<Value, String> {
	if !matches!(op, "stat" | "read" | "update") { return Err(DENIED.into()); }
	let parent: &Path = path.parent().ok_or(DENIED)?;
	let name: &str = path.file_name().and_then(|s| s.to_str()).ok_or(DENIED)?;
	dispatch(parent, op, name, None, data)
}
