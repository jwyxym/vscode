'use strict';
performance.mark('code/didStartRenderer');
globalThis._VSCODE_FILE_ROOT = new URL('/out/', location.href).href;
const $ = id => document.getElementById(id);
const invoke = (name, args) => window.__TAURI__.core.invoke(name, args);
const notifyError = text => {
	$('status').textContent = text;
	$('status').hidden = false;
	$('status').onclick = () => { $('status').hidden = true; };
};
const report = error => { console.error(error); notifyError(String(error)); };
const guard = fn => (...args) => Promise.resolve().then(() => fn(...args)).catch(report);
let root, uri, launchUri, execute, searchText, change, loaded = false;
let openingLaunch = Promise.resolve();
let level = Number(localStorage.getItem('desktop.zoom')) || 0;
const zoom = async next => {
	level = Math.min(6, Math.max(-5, next));
	await invoke('zoom', {level});
	localStorage.setItem('desktop.zoom', String(level));
};
const choose = guard(async () => {
	if (!loaded) { return; }
	if (await invoke('choose_folder')) { location.reload(); }
});
const pathOf = resource => {
	if (!root || resource.scheme !== 'native' || resource.authority !== root.id || (resource.path !== '/' + root.name && !resource.path.startsWith('/' + root.name + '/'))) {
		throw new Error('拒绝访问当前工作区之外的路径');
	}
	return resource.path.slice(root.name.length + 2);
};
const encode = bytes => {
	const pieces = [];
	for (let i = 0; i < bytes.length; i += 16384) { pieces.push(String.fromCharCode(...bytes.subarray(i, i + 16384))); }
	return btoa(pieces.join(''));
};
// No timers: expiry is checked only when the workbench requests metadata.
const stats = new Map();
const invalidateStat = (path, structural) => {
	stats.delete(path);
	if (!structural) { return; }
	stats.delete(path.slice(0, Math.max(0, path.lastIndexOf('/'))));
	for (const key of stats.keys()) {
		if (key.startsWith(path + '/')) { stats.delete(key); }
	}
};
const fetchFile = (op, path, target = null, data = null) => {
	const request = () => invoke('fs_call', {id:root.id, op, path, target, data});
	if (op === 'read' || op === 'list') { return request(); }
	if (op !== 'stat') {
		const clear = () => { invalidateStat(path,true); if (target) { invalidateStat(target,true); } };
		clear();
		return request().finally(clear);
	}
	const cached = stats.get(path);
	if (cached && cached.until > performance.now()) { return cached.promise; }
	if (stats.size >= 512) { stats.delete(stats.keys().next().value); }
	const entry = {until:Infinity, promise:request()};
	stats.set(path, entry);
	entry.promise.then(() => {
		entry.until = performance.now() + (path || root.warning ? 200 : 5000);
	}, () => { if (stats.get(path) === entry) { stats.delete(path); } });
	return entry.promise;
};
const panels = new Map();
const show = (text, placeholder) => {
	if (!root) { return choose(); }
	if (searchText !== text) {
		if (panels.has(searchText)) { panels.get(searchText).query = $('query').value; }
		if (!panels.has(text)) {
			const results = document.createElement('div');
			results.id = 'results';
			panels.set(text, {query:'', results, request:0});
		}
		const panel = panels.get(text);
		$('results').replaceWith(panel.results);
		$('query').value = panel.query;
		searchText = text;
	}
	$('query').placeholder = placeholder;
	$('panel').hidden = false;
	$('query').focus();
	$('query').select();
};
const hide = () => { $('panel').hidden = true; };
const analyzeFile = async resource => {
	const panel = panels.get('bun');
	const request = ++panel.request;
	const path = pathOf(resource);
	const language = path.split('.').pop().toLowerCase();
	if (!['ts','tsx','js','jsx','mjs','cjs','mts','cts'].includes(language)) { throw new Error('请选择 JS / TS 文件'); }
	const source = new TextDecoder().decode(Uint8Array.from(atob(await fetchFile('read',path)), c => c.charCodeAt(0)));
	const result = await invoke('analyze', {source, language: ['mjs','cjs'].includes(language) ? 'js' : language});
	if (request !== panel.request) { return; }
	panel.results.textContent = `Bun ${result.version}  ·  ${path}（已保存版本）\n\n` + (result.error ?? `导入\n${result.imports.map(i => i.path).join('\n') || '—'}\n\n导出\n${result.exports.join('\n') || '—'}`);
};
const findFiles = () => show(false, '按文件名查找 · Enter');
const searchWorkspace = () => {
	hide();
	return execute('workbench.view.search');
};
const scanModule = () => show('bun', '输入 JS / TS 文件名，选择文件后使用 Bun 分析导入和导出');
const installControls = () => {
	const bar = document.querySelector('#workbench .part.titlebar .titlebar-container');
	if (!bar || bar.querySelector('.desktop-controls')) { return; }
	const current = window.__TAURI__.window.getCurrentWindow();
	const controls = document.createElement('div');
	controls.className = 'desktop-controls';
	const add = (label, icon, action) => {
		const button = document.createElement('button');
		button.title = label;
		button.setAttribute('aria-label', label);
		button.className = `codicon codicon-chrome-${icon}`;
		button.onclick = guard(action);
		controls.appendChild(button);
		return button;
	};
	add('最小化', 'minimize', () => current.minimize());
	const maximize = add('最大化', 'maximize', () => current.toggleMaximize());
	add('关闭', 'close', () => current.close());
	bar.querySelector('.titlebar-right').appendChild(controls);
	const sync = guard(async () => {
		const full = await current.isMaximized();
		maximize.title = full ? '还原' : '最大化';
		maximize.setAttribute('aria-label', maximize.title);
		maximize.className = `codicon codicon-chrome-${full ? 'restore' : 'maximize'}`;
	});
	window.addEventListener('resize', sync);
	sync();
	bar.addEventListener('mousedown', event => {
		if (event.button !== 0 || !event.target.matches('.titlebar-container,.titlebar-left,.titlebar-center,.titlebar-right,.titlebar-drag-region,.window-title,.titlebar-spacer')) { return; }
		event.preventDefault();
		(event.detail === 2 ? current.toggleMaximize() : current.startDragging()).catch(report);
	});
};
$('close').onclick = hide;
$('panel').querySelector('form').onsubmit = event => {
	event.preventDefault();
	const mode = searchText;
	const query = $('query').value.trim();
	if (!query) { return; }
	const panel = panels.get(mode);
	const request = ++panel.request;
	panel.results.textContent = '搜索中…';
	const channel = new window.__TAURI__.core.Channel();
	let received = false;
	channel.onmessage = rows => {
		if (request !== panel.request) { return; }
		if (!received) { panel.results.replaceChildren(); received = true; }
		const fragment = document.createDocumentFragment();
		for (const row of rows) {
			const button = document.createElement('button');
			button.textContent = row.path;
			button.onclick = guard(async () => {
				if (mode === 'bun') { return analyzeFile(uri(row.path)); }
				hide();
				await execute('vscode.open', uri(row.path), {selection: {start: {line: row.line - 1, character: 0}, end: {line: row.line - 1, character: 0}}});
			});
			fragment.appendChild(button);
		}
		panel.results.appendChild(fragment);
	};
	invoke('search', {query, text: false, module: mode === 'bun', options:null, channel}).then(() => {
		if (request === panel.request && !received) { panel.results.textContent = '没有匹配项'; }
	}).catch(error => { if (request === panel.request) { panel.results.textContent = String(error); } });
};
window.addEventListener('keydown', event => {
	if (event.key === 'Escape' && !$('panel').hidden) { hide(); event.stopImmediatePropagation(); return; }
	if (!event.ctrlKey || event.altKey) { return; }
	const key = event.key.toLowerCase();
	const action = ({'+':() => zoom(level+1),'=':() => zoom(level+1),'-':() => zoom(level-1),'0':() => zoom(0),'p':findFiles,'f':searchWorkspace})[key];
	if (!action || (key === 'f' && !event.shiftKey) || (key === 'p' && event.shiftKey)) { return; }
	event.preventDefault(); event.stopImmediatePropagation(); guard(action)();
}, true);
const enabledGlobs = expression => Object.keys(expression ?? {}).filter(key => expression[key] === true);
const range = (startLineNumber, startColumn, endLineNumber, endColumn) => ({startLineNumber,startColumn,endLineNumber,endColumn});
window.desktop = {
	nativeSearch: {
		async textSearch(query, progress, token) {
			const results = [];
			const content = query.contentPattern;
			if (token?.isCancellationRequested || !content.pattern || !query.folderQueries.length) { return {results,messages:[]}; }
			const id = crypto.randomUUID();
			const folders = query.folderQueries.map(folder => {
				const path = pathOf(folder.folder);
				const exclude = Array.isArray(folder.excludePattern) ? folder.excludePattern.map(item => item.pattern) : [folder.excludePattern];
				return {prefix:path ? path.replace(/\/$/,'')+'/' : '',include:enabledGlobs(folder.includePattern),exclude:enabledGlobs(Object.assign({}, query.excludePattern, ...exclude))};
			});
			const options = {id,folders,include:enabledGlobs(query.includePattern),ignoreGlobCase:query.ignoreGlobCase,
				disregardIgnoreFiles:query.folderQueries.every(folder => folder.disregardIgnoreFiles),
				regex:content.isRegExp,sensitive:content.isCaseSensitive,word:content.isWordMatch};
			const limit = Math.min(query.maxResults ?? 500, 500);
			const channel = new window.__TAURI__.core.Channel();
			let count = 0;
			let finish;
			const delivered = new Promise(resolve => { finish = resolve; });
			channel.onmessage = rows => {
				if (!rows.length) { finish(); return; }
				if (token?.isCancellationRequested) { return; }
				const files = new Map();
				for (const row of rows) {
					if (count >= limit) { break; }
					if (!files.has(row.path)) { files.set(row.path,{resource:uri(row.path),results:[]}); }
					const source = range(row.line,row.column,row.endLine,row.endColumn);
					const preview = range(0,row.offset,0,Math.min(row.preview.length,row.line===row.endLine ? row.offset+row.endColumn-row.column : row.preview.length));
					files.get(row.path).results.push({previewText:row.preview,rangeLocations:[{source,preview}]});
					count++;
				}
				for (const file of files.values()) { results.push(file); progress?.(file); }
			};
			const subscription = token?.onCancellationRequested(() => { finish(); invoke('cancel_search',{id}).catch(report); });
			try {
				await invoke('search',{query:content.pattern,text:true,module:false,options,channel});
				await delivered;
				return {results,limitHit:count>=limit,messages:[]};
			} finally { subscription?.dispose(); }
		}
	},
	options(URI, commands) {
		execute = commands.executeCommand;
		launchUri = file => URI.from({scheme:'launch-file',authority:file.id,path:'/'+file.name});
		uri = path => URI.from({scheme:'native',authority:root.id,path:`/${root.name}${path ? '/' + path : ''}`});
		return {
			additionalBuiltinExtensions:window.desktop.startup.extensions.map(id=>URI.from({scheme:'local-vsix',authority:id,path:'/extension'})),
			workspaceProvider: {workspace: root ? {folderUri:uri('')} : undefined, trusted:false, open:async () => { await choose(); return false; }},
			commands:[
				{id:'workbench.action.files.openFolder',handler:choose},
				{id:'desktop.openFolder',label:'Rust: 打开本地文件夹',handler:choose},
				{id:'desktop.files',label:'Rust: 查找文件',handler:findFiles},
				{id:'desktop.analyze',label:'Bun: 分析模块',handler:scanModule},
				...['zoomIn','zoomOut','zoomReset'].map((name,i) => ({id:'workbench.action.'+name,label:['放大','缩小','重置缩放'][i],handler:() => zoom([level+1,level-1,0][i])}))
			]
		};
	},
	openLaunchFiles() {
		if (!loaded) { return Promise.resolve(); }
		openingLaunch = openingLaunch.then(async () => {
			let batch;
			do {
				batch = await invoke('launch_files');
				if (!batch.files.length) { continue; }
				const resources = batch.files.map(launchUri);
				if (batch.diff) {
					await execute('_workbench.diff', resources[0], resources[1], undefined, [undefined,{pinned:true}]);
				} else {
					for (const [index, file] of batch.files.entries()) {
						// The browser build's vscode.open wrapper discards options and returns early.
						const options = {pinned:true};
						if (file.line) { options.selection = {startLineNumber:file.line,startColumn:file.column ?? 1}; }
						await execute('_workbench.open',resources[index],[undefined,options]);
					}
				}
				if (batch.wait) { window.desktop.waitForFiles?.(resources)?.catch(report); }
			} while (batch.more);
		}).catch(report);
		return openingLaunch;
	},
	extensionProvider(Emitter,codes,fsError) {
		const events = new Emitter();
		const call = async (resource,op) => {
			if (!/^\/extension(?:\/|$)/.test(resource.path)) { throw fsError('FileNotFound',codes.FileNotFound); }
			const path = resource.path.slice('/extension/'.length);
			try { return await invoke('extension_file',{op,path,id:resource.authority}); }
			catch (error) { throw fsError(String(error),codes[String(error).split(':')[0]] ?? codes.Unknown); }
		};
		return {
			capabilities:2 | 2048, onDidChangeFile:events.event, onDidChangeCapabilities:()=>({dispose() {}}),
			watch:()=>({dispose() {}}),stat:r=>call(r,'stat'),readdir:r=>call(r,'list'),
			readFile:async r=>Uint8Array.from(atob(await call(r,'read')),c=>c.charCodeAt(0))
		};
	},
	launchProvider(Emitter, codes, fsError) {
		const events = new Emitter();
		const denied = () => { throw fsError('NoPermissions',codes.NoPermissions); };
		const call = async (resource, op, data = null) => {
			if (resource.scheme !== 'launch-file' || !/^\/[^/]+$/.test(resource.path) || resource.query || resource.fragment) { return denied(); }
			try { return await invoke('launch_file_call',{id:resource.authority,name:resource.path.slice(1),op,data}); }
			catch (error) { throw fsError(String(error),codes[String(error).split(':')[0]] ?? codes.Unknown); }
		};
		return {
			capabilities:2,
			onDidChangeCapabilities:() => ({dispose() {}}), onDidChangeFile:events.event,
			watch:() => ({dispose() {}}), stat:resource => call(resource,'stat'),
			readFile:async resource => Uint8Array.from(atob(await call(resource,'read')),c => c.charCodeAt(0)),
			writeFile:async (resource,bytes,options) => {
				if (!options.overwrite) { throw fsError('FileExists',codes.FileExists); }
				await call(resource,'update',encode(bytes));
				events.fire([{resource,type:0}]);
			},
			readdir:denied, mkdir:denied, delete:denied, rename:denied, copy:denied
		};
	},
	provider(URI, Emitter, codes, fsError, profile = false) {
		const events = new Emitter();
		if (!profile) { change = events; }
		const relative = resource => resource.path.replace(/^\/+|\/+$/g, '');
		const call = async (op, resource, target, data) => {
			try {
				if (!profile) { return await fetchFile(op, pathOf(resource), target ? pathOf(target) : null, data); }
				const result = await invoke('profile_call', {op, path:relative(resource), target:target ? relative(target) : null, data:data ?? null});
				if (!['stat','list','read'].includes(op)) {
					const type = ['remove','removeTree','rename'].includes(op) ? 2 : ['mkdir','createData'].includes(op) ? 1 : 0;
					const changes = op === 'copy' ? [] : [{resource,type}];
					if (target) { changes.push({resource:target,type:1}); }
					events.fire(changes);
				}
				return result;
			}
			catch (error) { throw fsError(String(error), codes[String(error).split(':')[0]] ?? codes.Unknown); }
		};
		return {
			capabilities:2 | 8,
			onDidChangeCapabilities: () => ({dispose() {}}), onDidChangeFile:events.event,
			watch: () => ({dispose() {}}), stat:r => call('stat', r), readdir:r => call('list',r), mkdir:r => call('mkdir',r),
			readFile:async r => Uint8Array.from(atob(await call('read',r)), c => c.charCodeAt(0)),
			writeFile:(r, bytes, opts) => call(opts.create && !opts.overwrite ? 'createData' : opts.create ? 'write' : 'update',r,null,encode(bytes)),
			delete:(r, opts) => call(opts.recursive ? 'removeTree' : 'remove',r),
			rename:(r,to,opts) => call('rename',r,to,opts.overwrite ? 'overwrite' : null),
			copy:(r,to,opts) => call('copy',r,to,opts.overwrite ? 'overwrite' : null)
		};
	},
	ready() {
		loaded = true;
		installControls();
		if (root?.warning) { notifyError(root.warning); }
		if (root) { execute('workbench.view.explorer').catch(report); }
		window.desktop.openLaunchFiles();
	}
};
window.desktop.start = async () => {
	root = await invoke('current_folder').catch(error => { report(error); return null; });
	if (root) {
		await window.__TAURI__.event.listen('workspace-change', ({payload}) => {
			if (payload.id !== root.id) { return; }
			if (payload.rescan) { stats.clear(); }
			for (const {path,type} of payload.changes) { invalidateStat(path,type !== 0); }
			if (!change || !uri) { return; }
			if (payload.changes.length) {
				change.fire(payload.changes.map(({path,type}) => ({resource:uri(path),type})));
			}
			if (loaded && payload.rescan) { execute('desktop.refreshTree').catch(report); }
		});
	}
	await zoom(level);
};
