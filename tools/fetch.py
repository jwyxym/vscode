"""Download fixed upstream archives. No package manager or post-install scripts."""
import concurrent.futures, hashlib, os, pathlib, platform, subprocess, sys
ROOT = pathlib.Path(__file__).resolve().parents[1]
CACHE = ROOT / '.cache'
CACHE.mkdir(exist_ok=True)
WEB = 'openvscode-server-v1.109.5-linux-x64'
SYSTEM = {'win32':'windows', 'linux':'linux', 'darwin':'darwin'}[sys.platform]
ARCH = {'amd64':'x64', 'x86_64':'x64', 'arm64':'aarch64', 'aarch64':'aarch64'}[platform.machine().lower()]
BUN = f'bun-{SYSTEM}-{ARCH}'
EXECUTABLE = 'bun.exe' if SYSTEM == 'windows' else 'bun'
BUN_ARCHIVES = {
	'bun-windows-x64': (54437990, '815ab45ec7f549abf87e6869584b506eab088e24225683957b7e150b47d6de30'),
	'bun-windows-aarch64': (49051344, '41f57d49c3c6811888d9633c569e40b4eb1f7e92b5e5336e3abd3af03187d77a'),
	'bun-darwin-x64': (43473769, 'a4972e778cce4b6a194d7d289f326aa61576d71d80b7a53e9da2f3739566e5fd'),
	'bun-darwin-aarch64': (39827261, 'b5d6bc2e13caf14e57c89661e89efd073ff16165b41bfe43882616410609cd10'),
	'bun-linux-x64': (51336055, '94559b3b528995a49452f9f2404cec74f2efd7d06e0a000a8cd214b02c3666eb'),
	'bun-linux-aarch64': (51133631, '18656a3bf0ea5641f5796ae4213b75255579a70a0fded2f337933785568cdf84'),
}
ARCHIVES = [
	('web', f'gitpod-io/openvscode-server/releases/download/openvscode-server-v1.109.5/{WEB}.tar.gz', 76686959, 'b433bf4f0227321a7014d8460d10a8f958adc0f45aa79bd889e84e65e8f88363'),
	('bun', f'oven-sh/bun/releases/download/bun-v1.4.5/{BUN}.zip', *BUN_ARCHIVES[BUN])]

ZH = CACHE / 'zh-cn.vsix'
ZH_HASH = '7d2e4fd2d1830ec8fbfcaec42789baa496ac9c321300859a84db074dec167541'
ZH_URL = 'https://open-vsx.org/api/MS-CEINTL/vscode-language-pack-zh-hans/1.110.0/file/MS-CEINTL.vscode-language-pack-zh-hans-1.110.0.vsix'

def fetch(item):
	name, path, size, digest = item
	archive = CACHE / (name + '.archive')
	if archive.exists() and hashlib.sha256(archive.read_bytes()).hexdigest() == digest:
		return archive
	url = 'https://github.com/' + path
	if os.environ.get('GITHUB_ACTIONS') or SYSTEM != 'windows':
		subprocess.run(['curl','-fsSL','--retry','5',url,'-o',str(archive)],check=True)
		if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
			raise ValueError('SHA-256 mismatch: '+name)
		return archive
	url = subprocess.check_output(['curl.exe','-fsSI','--retry','5','--connect-timeout','6','-o','NUL','-w','%{redirect_url}',url],text=True).strip()
	if not url.startswith('https://release-assets.githubusercontent.com/'):
		raise ValueError('Unexpected GitHub redirect')
	step = 1024 * 1024
	def part(start):
		end = min(start + step, size) - 1
		file = CACHE / f'{name}.{start}'
		if not file.exists() or file.stat().st_size != end - start + 1:
			subprocess.run(['curl.exe','-fsSL','--retry','3','--max-time','80','-r',f'{start}-{end}',url,'-o',str(file)],check=True)
		if file.stat().st_size != end - start + 1:
			raise ValueError(file)
		return file
	with concurrent.futures.ThreadPoolExecutor(6) as pool:
		parts = list(pool.map(part, range(0, size, step)))
	with archive.open('wb') as out:
		for file in parts:
			out.write(file.read_bytes())
	if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
		raise ValueError('SHA-256 mismatch: '+name)
	print('Verified',name,flush=True)
	return archive

if __name__ == '__main__':
	with concurrent.futures.ThreadPoolExecutor(2) as pool:
		web, bun = pool.map(fetch, ARCHIVES)
	if not ZH.exists():
		subprocess.run(['curl','-fsSL','--retry','3',ZH_URL,'-o',str(ZH)],check=True)
	if hashlib.sha256(ZH.read_bytes()).hexdigest() != ZH_HASH:
		raise ValueError('Invalid language pack')
