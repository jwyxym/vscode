const version = Bun.version;
try {
	const parser = new Bun.Transpiler({loader:process.env.EDITOR_LOADER});
	const {imports, exports} = parser.scan(await Bun.stdin.text());
	console.log(JSON.stringify({version, imports:imports.map(item => item.path), exports}));
} catch (error) {
	console.log(JSON.stringify({version,error:String(error)}));
}
