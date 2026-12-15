"""Prepare a clean GitHub runner for a native Tauri release. No package manager."""
import hashlib, json, os, pathlib, re, subprocess, tarfile, zipfile
from fetch import ARCH, SYSTEM, EXECUTABLE, ROOT, CACHE

CLI = '2.13.1'
DIGESTS = {
	'x86_64-pc-windows-msvc': 'b4ecddd30c3150e0c9ca829a2b65d8c56e03adfb94bb9bb2437cafb2c0b32f3c',
	'aarch64-pc-windows-msvc': '95933c3b7efdba394e3033bf2af12e31ad00f3757dea190cb01ecf9a16c49d27',
	'x86_64-apple-darwin': 'e6e9fbb485e76150007e0977da7739195d1ff001b1eb9d0c59449871db4f9bc7',
	'aarch64-apple-darwin': '226c0e0983c7f94df459997f673a8a118c63771b0175f6acf5a21b9307f2f468',
	'x86_64-unknown-linux-gnu': 'a7ce5f42f83c7c6d943b64497969a36d496ca7a10f5be1c4e231e4c29684a245',
	'aarch64-unknown-linux-gnu': '2b90893a29fee1ea98a45220aac18fea5cd3ad3e01250269292942cf86a4e115',
}

def install_cli(target):
	ext = 'tgz' if SYSTEM == 'linux' else 'zip'
	name = f'cargo-tauri-{target}.{ext}'
	archive = CACHE/name
	url = f'https://github.com/tauri-apps/tauri/releases/download/tauri-cli-v{CLI}/{name}'
	subprocess.run(['curl','-fsSL','--retry','5',url,'-o',str(archive)],check=True)
	if hashlib.sha256(archive.read_bytes()).hexdigest() != DIGESTS[target]:
		raise ValueError('Tauri CLI checksum mismatch')
	binary = 'cargo-tauri.exe' if SYSTEM == 'windows' else 'cargo-tauri'
	out = pathlib.Path(os.environ['RUNNER_TEMP'])/'tauri-cli'
	out.mkdir(exist_ok=True)
	if ext == 'zip':
		with zipfile.ZipFile(archive) as z:
			data = z.read(next(f for f in z.namelist() if pathlib.PurePosixPath(f).name == binary))
	else:
		with tarfile.open(archive) as tar:
			data = tar.extractfile(next(f for f in tar if f.isfile() and pathlib.PurePosixPath(f.name).name == binary)).read()
	(out/binary).write_bytes(data)
	(out/binary).chmod(0o755)
	with open(os.environ['GITHUB_PATH'],'a',encoding='utf-8') as stream:
		print(out,file=stream)

def configure(config, version):
	if not re.fullmatch(r'(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}',version):
		raise ValueError('Expected a numeric x.y.z tag')
	config['version'] = version
	bundle = config['bundle']
	bundle['targets'] = {'windows':['nsis'],'darwin':['dmg'],'linux':['deb','rpm']}[SYSTEM]
	bundle['resources'] = {'runtime/'+EXECUTABLE:EXECUTABLE,'runtime/NOTICE.txt':'THIRD-PARTY.txt'}
	if SYSTEM != 'windows':
		bundle['icon'] = ['icons/icon.png']
	else:
		bundle['windows'] = {'nsis': {'installMode': 'currentUser'}}
	if SYSTEM == 'linux':
		config['mainBinaryName'] = 'tauri2-vscode'
	if SYSTEM == 'darwin':
		bundle['macOS'] = {'signingIdentity':'-'}
	return config

if __name__ == '__main__':
	if os.environ.get('GITHUB_ACTIONS') != 'true':
		raise SystemExit('Only modify an ephemeral Actions checkout')
	target = os.environ['TARGET']
	if not target.startswith(('x86_64' if ARCH == 'x64' else 'aarch64')+'-') or SYSTEM not in target:
		raise ValueError(f'Runner does not match {target}')
	path = ROOT/'src-tauri/tauri.conf.json'
	config = configure(json.loads(path.read_text(encoding='utf-8')),os.environ['GITHUB_REF_NAME'])
	path.write_text(json.dumps(config,indent=2),encoding='utf-8')
	install_cli(target)
