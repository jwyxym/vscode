try {
	const api = window.desktop;
	api.startup = await invoke('startup');
	if (api.startup.english) { document.documentElement.lang = 'en'; }
	await import(api.startup.english ? './out/nls.en.js' : './out/nls.messages.js');
	api.waitForFiles = async resources => {
		await execute('desktop.wait',resources);
		if (!await execute('desktop.dirty')) { await window.__TAURI__.window.getCurrentWindow().close(); }
	};
	await window.__TAURI__.event.listen('desktop-launch',guard(async ({payload:switchFolder}) => {
		if (!switchFolder) { await api.openLaunchFiles(); return; }
		if (!loaded || await execute('desktop.dirty')) {
			await invoke('cancel_folder');
			notifyError('无法切换目录，请等待加载完成并保存修改后重试。');
			return;
		}
		location.reload();
	}));
	await api.start();
	await import('./out/vs/code/browser/workbench/workbench.js');
} catch (error) {
	console.error(error);
	notifyError(`启动失败：${error.message ?? error}`);
}
