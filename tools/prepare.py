"""Stage only browser assets; patch the three adapters in a digest-pinned bundle."""
from fetch import ROOT, CACHE, WEB, ARCHIVES, ZH, ZH_HASH, BUN, EXECUTABLE
import json, re
import tarfile, shutil, hashlib, pathlib, zipfile, tempfile

archive = CACHE / 'web.archive'
bun = CACHE / 'bun.archive'
for f, meta in zip([archive,bun], ARCHIVES):
	if hashlib.sha256(f.read_bytes()).hexdigest() != meta[-1]:
		raise ValueError(f'Invalid archive {f}')
runtime = ROOT / 'src-tauri' / 'runtime'
runtime.mkdir(exist_ok=True)
with zipfile.ZipFile(bun) as z:
	with z.open(f'{BUN}/{EXECUTABLE}') as src, (runtime/EXECUTABLE).open('wb') as out:
		shutil.copyfileobj(src, out)
(runtime/EXECUTABLE).chmod(0o755)

def patch(code):
	# Exact symbols are from OpenVSCode 1.109.5 only; never fuzzy-patch a new release.
	# Tauri rejects frontendDist/node_modules even when it only contains browser assets.
	# Preserve the VS Code module layout under a different, static-only directory.
	code = code.replace('vs/../../node_modules', 'vs/../../vendor-assets')
	def replace(old, new):
		nonlocal code
		if code.count(old) != 1:
			raise RuntimeError('Revalidate workbench adapter: '+old)
		code = code.replace(old,new)
	replace('e.registerProvider(K.vscodeUserData,c)', 'e.registerProvider(K.vscodeUserData,globalThis.desktop.provider(N,E,Si,jn,true))')
	replace('e.registerProvider(K.tmp,new AU)', 'e.registerProvider(K.tmp,new AU),e.registerProvider("native",globalThis.desktop.provider(N,E,Si,jn)),e.registerProvider("launch-file",globalThis.desktop.launchProvider(E,Si,jn)),e.registerProvider("local-vsix",globalThis.desktop.extensionProvider(E,Si,jn))')
	replace('get disableExtensions(){return this.b?.get("disableExtensions")==="true"}', 'get disableExtensions(){return globalThis.desktop.startup.disableExtensions||this.b?.get("disableExtensions")==="true"}')
	replace('function RTn(s,e){if(es("code/didLoadWorkbenchMain")', 'function RTn(s,e){Fe.registerCommand("desktop.refreshTree",a=>a.get(Zr).refresh());Fe.registerCommand("desktop.dirty",a=>a.get(id).hasDirty);Fe.registerCommand("desktop.wait",(a,items)=>ILs(a,items.map(item=>N.revive(item))));if(es("code/didLoadWorkbenchMain")')
	replace('o={...t,remoteAuthority:window.location.host};RTn(Qe.document.body,', 'o={...t,...globalThis.desktop.options(N,oVi)};RTn(Qe.document.getElementById("workbench"),')
	replace('workspaceProvider:OTn.create(o)', 'workspaceProvider:o.workspaceProvider')
	# Register the native workspace with VS Code's text search service, not a second UI.
	replace('this.registerSearchResultProvider(K.file,1,c)', 'this.registerSearchResultProvider(K.file,1,c),this.registerSearchResultProvider("native",1,globalThis.desktop.nativeSearch)')
	# Keep the original File group/order, replacing the browser-only visibility guard.
	replace('command:{id:Wq.ID,title:d(3323,null)},order:2,when:jA', 'command:{id:"desktop.openFolder",title:"打开文件夹..."},order:2')
	replace('ex.complete(i)', 'ex.complete(i),globalThis.desktop.ready()')
	return code

modules = ('@vscode/iconv-lite-umd/','@vscode/tree-sitter-wasm/','@xterm/','vscode-textmate/','vscode-oniguruma/','jschardet/','katex/','@vscode/codicons/')
notices = ['Tauri Code: OpenVSCode Server 1.109.5 web assets, modified desktop bridge.\nhttps://github.com/gitpod-io/openvscode-server\nBun 1.4.5, unmodified '+BUN+' runtime. https://github.com/oven-sh/bun\nRun bun.exe --help for runtime information.']
with tempfile.TemporaryDirectory(dir=CACHE) as tmp:
	stage = pathlib.Path(tmp)
	shutil.copytree(ROOT/'frontend',stage,dirs_exist_ok=True)
	shutil.copyfile(ROOT/'src-tauri/icons/icon.ico',stage/'favicon.ico')
	with tarfile.open(archive, 'r:gz') as tar:
		for entry in tar:
			if not entry.isfile() or not entry.name.startswith(WEB+'/'):
				continue
			path = entry.name[len(WEB)+1:]
			if path.lower() in ['license','license.txt','thirdpartynotices.txt']:
				notices.append(tar.extractfile(entry).read().decode('utf-8','replace'))
			if not (path.startswith(('out/vs/','extensions/','out/nls.','out/media/')) or (path.startswith('node_modules/') and path[13:].startswith(modules))):
				continue
			if path.endswith(('.map','.node','.sh','.exe','.ps1','.dll','.so','.dylib')) or '/node/' in path or '/node_modules/' in path:
				continue
			# This is a static resource, not an installable Node dependency tree.
			output_path = 'vendor-assets/'+path[len('node_modules/'):] if path.startswith('node_modules/') else path
			file = (stage/output_path).resolve()
			if not file.is_relative_to(stage.resolve()):
				raise ValueError(path)
			file.parent.mkdir(parents=True,exist_ok=True)
			data = tar.extractfile(entry).read()
			if path == 'out/vs/code/browser/workbench/workbench.js':
				data = patch(data.decode()).encode()
			elif path.startswith('out/') and path.endswith('.js') and b'vs/../../node_modules' in data:
				data = data.replace(b'vs/../../node_modules', b'vs/../../vendor-assets')
			file.write_bytes(data)
	for item in ['out/vs/code/browser/workbench/workbench.js','out/nls.messages.js','out/vs/code/browser/workbench/workbench.css','extensions/theme-defaults/package.json','vendor-assets/vscode-oniguruma/release/onig.wasm']:
		if not (stage/item).is_file():
			raise RuntimeError('Missing web asset: '+item)
	if hashlib.sha256(ZH.read_bytes()).hexdigest() != ZH_HASH:
		raise ValueError('Invalid localization archive')
	with zipfile.ZipFile(ZH) as z:
		translations = json.loads(z.read('extension/translations/main.i18n.json'))['contents']
	keys = json.loads((stage/'out/nls.keys.json').read_text(encoding='utf-8'))
	values = json.loads((stage/'out/nls.messages.json').read_text(encoding='utf-8'))
	(stage/'out/nls.en.js').write_text('globalThis._VSCODE_NLS_LANGUAGE="en";globalThis._VSCODE_NLS_MESSAGES='+json.dumps(values,ensure_ascii=False)+';',encoding='utf-8')
	index = translated = 0
	for module, names in keys:
		for key in names:
			value = translations.get(module,{}).get(key)
			if value and values[index] and sorted(re.findall(r'\{\d+\}',value)) == sorted(re.findall(r'\{\d+\}',values[index])):
				values[index] = value
				translated += 1
			index += 1
	if index != len(values): raise RuntimeError('NLS keys mismatch')
	print('zh-cn indexed messages:',translated,'/',index)
	(stage/'out/nls.messages.js').write_text('globalThis._VSCODE_NLS_LANGUAGE="zh-cn";globalThis._VSCODE_NLS_MESSAGES='+json.dumps(values,ensure_ascii=False)+';',encoding='utf-8')
	# A previous preparation may have left node_modules in dist. Never leave it
	# behind: Tauri rejects the entire frontendDist before bundling starts.
	destination = ROOT/'dist'
	if destination.is_dir():
		shutil.rmtree(destination)
	shutil.copytree(stage,destination)
(runtime/'NOTICE.txt').write_text('\n\n'.join(notices),encoding='utf-8')
print('Staged Code OSS workbench, native adapter and standalone bun.exe')
