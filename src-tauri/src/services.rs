use crate::workspace::{Workspace, workspace_id};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::{DirEntry, WalkBuilder, WalkState};
use memchr::memchr;
use regex::{Regex, RegexBuilder};
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::{ModifyKind, RenameMode}};
use serde_json::{Value, json};
use std::{
	collections::BTreeMap,
	fs::{self, File, Metadata},
	io::{ErrorKind, Read},
	path::{Component, Path, PathBuf},
	sync::{
		Arc, Mutex,
		atomic::{AtomicBool, Ordering},
		mpsc::{self, Receiver, SyncSender, TrySendError},
	},
	thread,
	time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, State, ipc::Channel};

const MAX_RESULTS: usize = 500;
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PATHS: usize = 256;
const BATCH_TIME: Duration = Duration::from_millis(150);

fn is_link(meta: &Metadata) -> bool {
	#[cfg(windows)]
	{
		use std::os::windows::fs::MetadataExt;
		// Reject junctions and other reparse points as well as ordinary symlinks.
		if meta.file_attributes() & 0x400 != 0 {
			return true;
		}
	}
	meta.file_type().is_symlink()
}

fn directory(root: PathBuf) -> Result<PathBuf, String> {
	let root: PathBuf = root.canonicalize().map_err(|error| error.to_string())?;
	if !root.is_dir() {
		return Err("Workspace is not a directory".into());
	}
	Ok(root)
}

// Deleted paths may have a missing suffix. Validate every surviving ancestor instead
// of canonicalizing only the leaf, and never expose absolute or parent components.
fn relative(root: &Path, path: &Path, deleted_ok: bool) -> Option<String> {
	if is_link(&fs::symlink_metadata(root).ok()?) {
		return None;
	}
	let suffix: &Path = path.strip_prefix(root).ok()?;
	let mut current: PathBuf = root.to_owned();
	let mut parts: Vec<&str> = Vec::new();
	let mut missing: bool = false;
	for part in suffix.components() {
		let Component::Normal(name) = part else { return None };
		let name: &str = name.to_str()?;
		if name.eq_ignore_ascii_case(".git") || name.contains('\\') {
			return None;
		}
		parts.push(name);
		if missing {
			continue;
		}
		current.push(name);
		match fs::symlink_metadata(&current) {
			Ok(meta) if !is_link(&meta) => {}
			Err(error) if deleted_ok && error.kind() == ErrorKind::NotFound => {
				missing = true;
				current.pop();
			}
			_ => return None,
		}
	}
	if parts.is_empty() || !current.canonicalize().ok()?.starts_with(root) {
		return None;
	}
	Some(parts.join("/"))
}

fn include(entry: &DirEntry) -> bool {
	entry.depth() == 0 || (!entry.file_name().to_str().is_some_and(|name| name.eq_ignore_ascii_case(".git"))
		&& fs::symlink_metadata(entry.path()).is_ok_and(|meta| !is_link(&meta)))
}

fn read_text<'a>(root: &Path, path: &Path, bytes: &'a mut Vec<u8>) -> Option<&'a str> {
	let file: File = File::open(path).ok()?;
	let meta: Metadata = file.metadata().ok()?;
	if !meta.is_file() || meta.len() > MAX_BYTES || !path.canonicalize().ok()?.starts_with(root) {
		return None;
	}
	bytes.clear();
	file.take(MAX_BYTES + 1).read_to_end(bytes).ok()?;
	if bytes.len() > MAX_BYTES as usize || memchr(0, bytes).is_some() { return None; }
	std::str::from_utf8(bytes).ok()
}

#[derive(Default)]
pub struct Searches(Mutex<[Option<(String, Arc<AtomicBool>)>; 3]>);

#[tauri::command]
pub fn cancel_search(searches: State<'_, Searches>, id: String) {
	if let Ok(active) = searches.0.lock() {
		if let Some((current, stop)) = &active[1] {
			if current == &id { stop.store(true, Ordering::Relaxed); }
		}
	}
}

struct Batches {
	channel: Channel<Vec<Value>>,
	pending: Vec<Value>,
	count: usize,
	last: Instant,
}

impl Batches {
	fn flush(&mut self) -> bool {
		self.last = Instant::now();
		self.pending.is_empty() || self.channel.send(std::mem::take(&mut self.pending)).is_ok()
	}

	fn push(&mut self, row: Value) -> bool {
		if self.count >= MAX_RESULTS { return false; }
		self.pending.push(row);
		self.count += 1;
		if (self.count == 1 || self.pending.len() >= 32 || self.last.elapsed() >= Duration::from_millis(60)) && !self.flush() {
			return false;
		}
		self.count < MAX_RESULTS
	}
}

fn patterns(values: &Value, insensitive: bool) -> Result<GlobSet, String> {
	let mut builder: GlobSetBuilder = GlobSetBuilder::new();
	for pattern in values.as_array().into_iter().flatten().filter_map(Value::as_str) {
		builder.add(GlobBuilder::new(pattern).literal_separator(true).case_insensitive(insensitive)
			.backslash_escape(false).build().map_err(|e| e.to_string())?);
	}
	builder.build().map_err(|e| e.to_string())
}

fn scan(root: PathBuf, query: String, text: bool, channel: Channel<Vec<Value>>, cancelled: Arc<AtomicBool>, options: Value) -> Result<(), String> {
	let root: PathBuf = directory(root)?;
	if query.is_empty() || cancelled.load(Ordering::Relaxed) { return Ok(()); }
	let mut pattern: String = if options["regex"] == true { query } else { regex::escape(&query) };
	if options["word"] == true { pattern = format!(r"\b(?:{pattern})\b"); }
	let matcher: Regex = RegexBuilder::new(&pattern).case_insensitive(options["sensitive"] != true).multi_line(true).crlf(true).build().map_err(|e| e.to_string())?;
	let filters: Vec<(String, GlobSet, GlobSet)> = options["folders"].as_array().into_iter().flatten().map(|folder| {
		let insensitive: bool = options["ignoreGlobCase"] == true;
		Ok::<_, String>((folder["prefix"].as_str().unwrap_or_default().to_owned(), patterns(&folder["include"], insensitive)?, patterns(&folder["exclude"], insensitive)?))
	}).collect::<Result<_, String>>()?;
	let global: GlobSet = patterns(&options["include"], options["ignoreGlobCase"] == true)?;
	let batches: Mutex<Batches> = Mutex::new(Batches { channel, pending: Vec::new(), count: 0, last: Instant::now() });
	let threads: usize = thread::available_parallelism().map_or(2, |n| n.get().min(4));
	let mut walker: WalkBuilder = WalkBuilder::new(&root);
	let base: PathBuf = root.clone();
	let excluded: Vec<GlobSet> = filters.iter().filter(|(prefix, _, _)| prefix.is_empty()).map(|(_, _, set)| set.clone()).collect();
	let prune: bool = text && excluded.len() == filters.len() && !excluded.is_empty();
	walker.threads(threads).follow_links(false).hidden(false).parents(false).filter_entry(move |entry: &DirEntry| {
		if prune && entry.depth() != 0 && entry.file_type().is_some_and(|kind| kind.is_dir()) {
			if let Ok(relative) = entry.path().strip_prefix(&base) {
				if excluded.iter().all(|set| set.is_match(relative)) { return false; }
			}
		}
		include(entry)
	});
	if text {
		walker.max_filesize(Some(MAX_BYTES));
		if options["disregardIgnoreFiles"] == true { walker.ignore(false).git_ignore(false).git_global(false).git_exclude(false); }
	}
	let allowed = |name: &str| -> bool {
		(global.is_empty() || global.is_match(name)) && filters.iter().any(|(prefix, include, exclude)| {
			let Some(local) = name.strip_prefix(prefix) else { return false };
			(include.is_empty() || include.is_match(local)) && !Path::new(local).ancestors().any(|ancestor| exclude.is_match(ancestor))
		})
	};
	let emit = |row: Value| -> bool {
		!cancelled.load(Ordering::Relaxed) && batches.lock().is_ok_and(|mut batch| batch.push(row))
	};
	walker.build_parallel().run(|| {
		let mut bytes: Vec<u8> = Vec::new();
		let matcher: Regex = matcher.clone();
		let root: &Path = &root;
		let stop: &AtomicBool = &cancelled;
		Box::new(move |item: Result<DirEntry, ignore::Error>| {
			if stop.load(Ordering::Relaxed) { return WalkState::Quit; }
			let Ok(entry) = item else { return WalkState::Continue };
			if !entry.file_type().is_some_and(|kind| kind.is_file()) { return WalkState::Continue; }
			let path: &Path = entry.path();
			if !text {
				let Some(suffix) = path.strip_prefix(root).ok().and_then(Path::to_str) else { return WalkState::Continue };
				if !matcher.is_match(&suffix.replace('\\', "/")) { return WalkState::Continue; }
			}
			let Some(name) = relative(root, path, false) else { return WalkState::Continue };
			if !text {
				return if emit(json!({"path":name,"line":1,"preview":""})) { WalkState::Continue } else { WalkState::Quit };
			}
			if !allowed(&name) { return WalkState::Continue; }
			let Some(content) = read_text(root, path, &mut bytes) else { return WalkState::Continue };
			let content: &str = content.strip_prefix('\u{feff}').unwrap_or(content);
			let mut cursor: usize = 0;
			let mut line: usize = 0;
			let mut column: usize = 0;
			for hit in matcher.find_iter(content) {
				if stop.load(Ordering::Relaxed) { return WalkState::Quit; }
				let before: &str = &content[cursor..hit.start()];
				let breaks: usize = memchr::memchr_iter(b'\n', before.as_bytes()).count();
				line += breaks;
				if breaks != 0 { column = 0; }
				column += before.rsplit('\n').next().unwrap_or_default().encode_utf16().count();
				let left: usize = content[..hit.start()].chars().rev().take(64).take_while(|ch| *ch != '\n').map(char::len_utf8).sum();
				let start: usize = hit.start() - left;
				let preview_column: usize = content[start..hit.start()].encode_utf16().count();
				let matched: &str = hit.as_str();
				let lines: usize = memchr::memchr_iter(b'\n', matched.as_bytes()).count();
				let tail: usize = matched.rsplit('\n').next().unwrap_or_default().encode_utf16().count();
				let end: usize = if lines == 0 { column + tail } else { tail };
				let preview: String = content[start..].chars().take(320).take_while(|c| *c != '\r' && *c != '\n').collect();
				if !emit(json!({"path":name,"line":line,"column":column,"endLine":line+lines,"endColumn":end,"preview":preview,"offset":preview_column})) { return WalkState::Quit; }
				cursor = hit.end();
				line += lines;
				column = end;
			}
			WalkState::Continue
		})
	});
	let mut batch: Batches = batches.into_inner().map_err(|_| "Search interrupted")?;
	if !cancelled.load(Ordering::Relaxed) && !batch.flush() { return Err("Search channel closed".into()); }
	Ok(())
}

#[tauri::command]
pub async fn search(state: State<'_, Workspace>, searches: State<'_, Searches>, query: String, text: bool, module: bool, channel: Channel<Vec<Value>>, options: Option<Value>) -> Result<(), String> {
	let root: PathBuf = state.root()?;
	let options: Value = options.unwrap_or(Value::Null);
	let id: String = options["id"].as_str().unwrap_or_default().to_owned();
	let slot: usize = if module { 2 } else { usize::from(text) };
	let cancelled: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
	if let Some((_, previous)) = searches.0.lock().map_err(|_| "Search unavailable")?[slot].replace((id, cancelled.clone())) {
		previous.store(true, Ordering::Relaxed);
	}
	tauri::async_runtime::spawn_blocking(move || {
		scan(root, query, text, channel.clone(), cancelled, options)?;
		// The command reply can overtake large IPC batches. End on the ordered channel.
		if text { channel.send(Vec::new()).map_err(|e| e.to_string())?; }
		Ok(())
	})
		.await.map_err(|error| error.to_string())?
}

type Change = notify::Result<Event>;

struct ActiveWatch {
	_watcher: RecommendedWatcher,
	active: Arc<AtomicBool>,
}

impl Drop for ActiveWatch {
	fn drop(&mut self) {
		self.active.store(false, Ordering::Release);
	}
}

#[derive(Default)]
pub struct Watch(Mutex<Option<ActiveWatch>>);

impl Watch {
	pub fn start(&self, app: &AppHandle, root: PathBuf) -> Result<(), String> {
		let root: PathBuf = directory(root)?;
		let (sender, receiver): (SyncSender<Change>, Receiver<Change>) = mpsc::sync_channel(MAX_PATHS);
		let overflow: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
		let full: Arc<AtomicBool> = Arc::clone(&overflow);
		// Drop browser cache churn before it can fill the bounded event queue.
		let portable: Option<PathBuf> = app.state::<crate::workspace::Profile>().data_dir()
			.and_then(|path| path.canonicalize().ok())
			.filter(|data| data != &root && data.starts_with(&root));
		let watched: PathBuf = root.clone();
		let mut watcher: RecommendedWatcher = RecommendedWatcher::new(move |change: Change| {
			if let Ok(event) = &change {
				if matches!(event.kind, EventKind::Access(_)) { return; }
				if !event.need_rescan() && !event.paths.is_empty() && event.paths.iter().all(|path| {
					portable.as_ref().is_some_and(|data| path.starts_with(data)) ||
					path.strip_prefix(&watched).is_ok_and(|suffix| suffix.iter().any(|part| part.eq_ignore_ascii_case(".git")))
				}) { return; }
			}
			if let Err(TrySendError::Full(_)) = sender.try_send(change) {
				full.store(true, Ordering::Release);
			}
		}, Config::default().with_follow_symlinks(false)).map_err(|error| error.to_string())?;
		watcher.watch(&root, RecursiveMode::Recursive).map_err(|error| error.to_string())?;
		let active: Arc<AtomicBool> = Arc::new(AtomicBool::new(true));
		let running: Arc<AtomicBool> = Arc::clone(&active);
		let handle: AppHandle = app.clone();
		thread::Builder::new().name("workspace-changes".into()).spawn(move || {
			deliver(handle, root, receiver, running, overflow);
		}).map_err(|error| error.to_string())?;
		let previous: Option<ActiveWatch> = self.0.lock().map_err(|_| "Workspace watcher unavailable")?
			.replace(ActiveWatch { _watcher: watcher, active });
		drop(previous);
		Ok(())
	}
}

// VS Code FileChangeType: UPDATED = 0, ADDED = 1, DELETED = 2.
#[derive(Clone, Copy, PartialEq)]
enum Delta { Updated, Added, Deleted }

fn classify(kind: EventKind, index: usize) -> Delta {
	match kind {
		EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(RenameMode::To)) => Delta::Added,
		EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(RenameMode::From)) => Delta::Deleted,
		EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => if index == 0 { Delta::Deleted } else { Delta::Added },
		_ => Delta::Updated,
	}
}

fn deliver(app: AppHandle, root: PathBuf, receiver: Receiver<Change>, active: Arc<AtomicBool>, overflow: Arc<AtomicBool>) {
	let id: String = workspace_id(&root);
	while let Ok(first) = receiver.recv() {
		let until: Instant = Instant::now() + BATCH_TIME;
		let mut pending: BTreeMap<PathBuf, Delta> = BTreeMap::new();
		let mut rescan: bool = false;
		let mut next: Change = first;
		loop {
			if !active.load(Ordering::Acquire) {
				return;
			}
			match next {
				Ok(event) if !event.need_rescan() && !event.paths.is_empty() => {
					for (index, path) in event.paths.into_iter().enumerate() {
						if path == root || pending.len() >= MAX_PATHS {
							rescan = true;
							break;
						}
						let delta: Delta = classify(event.kind, index);
						match (pending.get(&path).copied(), delta) {
							(Some(Delta::Added), Delta::Deleted) => { pending.remove(&path); }
							(Some(Delta::Deleted), Delta::Added) => { pending.insert(path, Delta::Updated); }
							(Some(_), Delta::Updated) => {}
							_ => { pending.insert(path, delta); }
						}
					}
				}
				_ => rescan = true,
			}
			let remaining: Duration = until.saturating_duration_since(Instant::now());
			if remaining.is_zero() {
				break;
			}
			let Ok(change) = receiver.recv_timeout(remaining) else { break };
			next = change;
		}
		rescan |= overflow.swap(false, Ordering::AcqRel);
		let changes: Vec<Value> = pending.into_iter().filter_map(|(path, delta)| {
			let name: String = relative(&root, &path, true)?;
			let kind: u8 = match fs::symlink_metadata(&path) {
				Ok(meta) if !is_link(&meta) => u8::from(delta == Delta::Added),
				Err(error) if error.kind() == ErrorKind::NotFound => 2,
				_ => return None,
			};
			Some(json!({"path":name,"type":kind}))
		}).collect();
		if active.load(Ordering::Acquire) && (rescan || !changes.is_empty()) {
			let _ = app.emit("workspace-change", json!({ "id":id, "changes":changes, "rescan":rescan }));
		}
	}
}
