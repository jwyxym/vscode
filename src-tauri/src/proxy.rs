use crate::cli::Launch;
use reqwest::{NoProxy, Proxy, blocking::{Client, ClientBuilder}};
use serde_json::Value;
use std::{env, fs, io::ErrorKind, path::Path, process::Command, time::Duration};
use tauri::{App, Url, WebviewWindowBuilder, Wry};

const INVALID: &str = "代理地址无效：仅允许不含凭据、路径和参数的 HTTP、HTTPS 或 SOCKS5 地址";
const LOCAL: &[&str] = &["localhost", "*.localhost", "ipc.localhost", "tauri.localhost", "127.0.0.1", "[::1]"];

type Builder<'a> = WebviewWindowBuilder<'a, Wry, App<Wry>>;

// Never derive Debug: even private network names should not be logged.
#[derive(Default)]
struct Routes {
	http: Option<String>,
	https: Option<String>,
}

pub struct Network {
	pub locale: Option<String>,
	routes: Routes,
	bypass: Vec<String>,
	direct: bool,
	#[cfg(windows)]
	system: bool,
	#[cfg(windows)]
	disable_gpu: bool,
}

// JSONC: preserve escapes and comment delimiters inside strings. Blanking comments
// keeps line offsets intact, including when a trailing comma precedes a comment.
fn jsonc(path: &Path) -> Result<Value, String> {
	let invalid: String = format!("{} 不是有效的 JSONC 对象", path.display());
	let raw: String = match fs::read_to_string(path) {
		Ok(text) => text,
		Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Value::Null),
		Err(_) => return Err(format!("无法读取 {}", path.display())),
	};
	let mut bytes: Vec<u8> = raw.trim_start_matches('\u{feff}').as_bytes().to_vec();
	let mut i: usize = 0;
	let mut comma: Option<usize> = None;
	let mut string: bool = false;
	while i < bytes.len() {
		if string {
			if bytes[i] == b'\\' { i += 2; continue; }
			if bytes[i] == b'"' { string = false; }
		} else if bytes[i..].starts_with(b"//") {
			while i < bytes.len() && !matches!(bytes[i], b'\r' | b'\n') { bytes[i] = b' '; i += 1; }
			continue;
		} else if bytes[i..].starts_with(b"/*") {
			let start: usize = i;
			i += 2;
			while i < bytes.len() && !bytes[i..].starts_with(b"*/") { i += 1; }
			if i == bytes.len() { return Err(invalid); }
			i += 2;
			bytes[start..i].fill(b' ');
			continue;
		} else if !bytes[i].is_ascii_whitespace() {
			if matches!(bytes[i], b'}' | b']') {
				if let Some(index) = comma { bytes[index] = b' '; }
			}
			comma = (bytes[i] == b',').then_some(i);
			string = bytes[i] == b'"';
		}
		i += 1;
	}
	if bytes.iter().all(u8::is_ascii_whitespace) { return Ok(Value::Null); }
	serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object).ok_or(invalid)
}

fn endpoint(raw: &str) -> Result<String, String> {
	let input: String = if raw.contains("://") { raw.to_owned() } else { format!("http://{raw}") };
	if input.len() > 512 || !input.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.:/[]_".contains(&b)) { return Err(INVALID.into()); }
	let url: Url = Url::parse(&input).map_err(|_| INVALID)?;
	if !matches!(url.scheme(), "http" | "https" | "socks5") || !matches!(url.path(), "" | "/") { return Err(INVALID.into()); }
	let host: &str = url.host_str().ok_or(INVALID)?;
	let port: u16 = url.port_or_known_default().unwrap_or(1080);
	if host.is_empty() || port == 0 { return Err(INVALID.into()); }
	Ok(format!("{}://{host}:{port}", url.scheme()))
}

fn servers(value: &str) -> Result<Routes, String> {
	if !value.contains('=') {
		let server: String = endpoint(value)?;
		return Ok(Routes { http: Some(server.clone()), https: Some(server) });
	}
	let mut routes: Routes = Routes::default();
	let mut fallback: Option<String> = None;
	for rule in value.split(';').map(str::trim).filter(|s| !s.is_empty()) {
		let (protocol, address): (&str, &str) = rule.split_once('=').ok_or(INVALID)?;
		match protocol.to_ascii_lowercase().as_str() {
			"http" => routes.http = Some(endpoint(address)?),
			"https" => routes.https = Some(endpoint(address)?),
			"socks" => fallback = Some(endpoint(&format!("socks5://{address}"))?),
			"ftp" => continue,
			_ => return Err(INVALID.into()),
		}
	}
	routes.http = routes.http.or_else(|| fallback.clone());
	routes.https = routes.https.or(fallback);
	if routes.http.is_none() && routes.https.is_none() { return Err(INVALID.into()); }
	Ok(routes)
}

fn variable(name: &str) -> Option<String> {
	[name.to_ascii_lowercase(), name.to_owned()].iter().filter_map(|key| env::var(key).ok()).find(|s| !s.trim().is_empty())
}

#[cfg(windows)]
fn system_proxy() -> Result<(Routes, String), String> {
	use winreg::{RegKey, enums::HKEY_CURRENT_USER};
	let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings") else { return Ok(Default::default()) };
	if key.get_value::<u32, _>("ProxyEnable").unwrap_or(0) == 0 { return Ok(Default::default()); }
	let server: String = key.get_value("ProxyServer").unwrap_or_default();
	if server.is_empty() { return Ok(Default::default()); }
	Ok((servers(&server)?, key.get_value("ProxyOverride").unwrap_or_default()))
}

#[cfg(not(windows))]
fn system_proxy() -> Result<(Routes, String), String> { Ok(Default::default()) }

pub fn load(user_data: &Path, launch: &Launch) -> Result<Network, String> {
	let settings: Value = jsonc(&user_data.join("User/settings.json"))?;
	let argv: Value = jsonc(&user_data.join("User/argv.json"))?;
	let locale: Option<String> = launch.locale.clone().or_else(|| argv["locale"].as_str().map(str::to_owned));
	if locale.as_ref().is_some_and(|s| s.is_empty() || s.len() > 64 || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')) {
		return Err("无效的 locale".into());
	}
	let cli: Option<&str> = launch.proxy_server.as_deref();
	let startup: Option<&str> = argv["proxy-server"].as_str().filter(|s| !s.is_empty());
	let direct: bool = launch.no_proxy_server || (cli.is_none() && (argv["no-proxy-server"] == true || (startup.is_none() && settings["http.proxySupport"] == "off")));
	let explicit: Option<&str> = cli.or(startup).or_else(|| settings["http.proxy"].as_str().filter(|s| !s.is_empty()));
	let mut system: bool = false;
	let mut overrides: String = String::new();
	let routes: Routes = if direct {
		Routes::default()
	} else if let Some(address) = explicit {
		servers(address)?
	} else {
		let all: Option<String> = variable("ALL_PROXY");
		let http: Option<String> = variable("HTTP_PROXY").or_else(|| all.clone());
		let https: Option<String> = variable("HTTPS_PROXY").or(all).or_else(|| http.clone());
		if http.is_some() || https.is_some() {
			Routes { http: http.as_deref().map(endpoint).transpose()?, https: https.as_deref().map(endpoint).transpose()? }
		} else {
			system = true;
			let (default, skip): (Routes, String) = system_proxy()?;
			overrides = skip;
			default
		}
	};
	let mut bypass: Vec<String> = LOCAL.iter().map(|s| (*s).to_owned()).collect();
	let configured: Option<String> = launch.proxy_bypass_list.clone().or_else(|| argv["proxy-bypass-list"].as_str().map(str::to_owned))
		.or_else(|| settings["http.noProxy"].as_array().map(|list| list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")))
		.or_else(|| settings["http.noProxy"].as_str().map(str::to_owned)).or_else(|| variable("NO_PROXY"));
	let skip: &str = configured.as_deref().unwrap_or(&overrides);
	if !direct {
		if skip.len() > 8192 { return Err("代理例外列表过长".into()); }
		for rule in skip.split([',',';']).map(str::trim).filter(|s| !s.is_empty()) {
			if rule != "<local>" && !rule.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_*/:[]".contains(&b)) {
				return Err("代理例外列表含不支持的字符".into());
			}
			if !bypass.iter().any(|s| s == rule) { bypass.push(rule.to_owned()); }
		}
	}
	#[cfg(not(windows))]
	let _ = system;
	Ok(Network { locale, routes, bypass, direct,
		#[cfg(windows)] system,
		#[cfg(windows)] disable_gpu: launch.disable_gpu || argv["disable-hardware-acceleration"] == true || argv["disable-gpu"] == true,
	})
}

impl Network {
	pub fn apply<'a>(&self, builder: Builder<'a>) -> Builder<'a> {
		#[cfg(windows)]
		{
			let mut args: Vec<String> = Vec::new();
			if self.disable_gpu { args.push("--disable-gpu".into()); }
			if let Some(locale) = &self.locale { args.push(format!("--lang={locale}")); }
			if self.direct { args.push("--no-proxy-server".into()); }
			else if !self.system {
				let mut rules: Vec<String> = Vec::new();
				if let Some(http) = &self.routes.http { rules.push(format!("http={http}")); }
				if let Some(https) = &self.routes.https { rules.push(format!("https={https}")); }
				let spec: String = if self.routes.http == self.routes.https { self.routes.http.clone().unwrap_or_default() } else { rules.join(";") };
				args.push(format!("--proxy-server={spec}"));
				args.push(format!("--proxy-bypass-list={}", self.bypass.join(";")));
			}
			if !args.is_empty() { return builder.additional_browser_args(&args.join(" ")); }
		}
		#[cfg(not(windows))]
		if let Some(server) = self.routes.https.as_ref().or(self.routes.http.as_ref()) {
			if let Ok(url) = Url::parse(server) {
				if matches!(url.scheme(), "http" | "socks5") { return builder.proxy_url(url); }
			}
		}
		builder
	}

	fn no_proxy(&self) -> String {
		self.bypass.iter().filter(|s| *s != "<local>").map(|s| s.strip_prefix("*.").unwrap_or(s)).collect::<Vec<_>>().join(",")
	}

	pub fn apply_command(&self, cmd: &mut Command) {
		for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"] {
			cmd.env_remove(key).env_remove(key.to_ascii_lowercase());
		}
		for (key, proxy) in [("HTTP_PROXY", &self.routes.http), ("HTTPS_PROXY", &self.routes.https)] {
			if let Some(server) = proxy { cmd.env(key, server).env(key.to_ascii_lowercase(), server); }
		}
		let bypass: String = if self.direct { "*".into() } else { self.no_proxy() };
		cmd.env("NO_PROXY", &bypass).env("no_proxy", &bypass);
	}

	pub fn client(&self) -> Result<Client, String> {
		// Start clean: never re-import inherited proxies, TLS overrides or credentials.
		let mut builder: ClientBuilder = Client::builder().no_proxy().https_only(true)
			.connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(120));
		if let Some(server) = &self.routes.https {
			let proxy: Proxy = Proxy::https(server.as_str()).map_err(|_| "无法配置 HTTPS 下载代理")?;
			builder = builder.proxy(proxy.no_proxy(NoProxy::from_string(&self.no_proxy())));
		}
		builder.build().map_err(|_| "无法初始化 HTTPS 下载客户端".into())
	}
}
