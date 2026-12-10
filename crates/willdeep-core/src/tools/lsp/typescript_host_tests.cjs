'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { fork, spawn } = require('node:child_process');
const { test } = require('node:test');
const { createHost } = require('./typescript_host.cjs');
const HOST = path.join(__dirname, 'typescript_host.cjs');
const runtimePath = process.env.WILLDEEP_TEST_TYPESCRIPT;
const languageServerPath = process.env.WILLDEEP_TEST_TSLS;

function fixture(t) {
    const directory = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'willdeep-ts-host-test-')));
    const beforeCleanup = [];
    t.after(async () => {
        try { for (const cleanup of beforeCleanup) await cleanup(); }
        finally { fs.rmSync(directory, { recursive: true, force: true }); }
    });
    function write(name, text) {
        const file = path.join(directory, name);
        fs.mkdirSync(path.dirname(file), { recursive: true });
        fs.writeFileSync(file, text);
        return file;
    }
    const root = path.join(directory, 'workspace');
    fs.mkdirSync(root);
    const library = path.join(directory, 'trusted/lib');
    fs.mkdirSync(library, { recursive: true });
    const manifest = { root, library, tsserver: path.join(library, 'tsserver.js'), files: [], violation: path.join(directory, 'violation') };
    function config(name, text) {
        const logical = write(`workspace/${name}`, text);
        manifest.files.push({ logical, canonical: fs.realpathSync(logical), text });
        return logical;
    }
    return { directory, write, root, manifest, config, beforeCleanup };
}

function actualExit(child, milliseconds) {
    if (child.exitCode !== null || child.signalCode !== null) return Promise.resolve({ code: child.exitCode, signal: child.signalCode });
    return new Promise((resolve, reject) => {
        const timer = setTimeout(() => { child.removeListener('exit', onExit); reject(new Error('owned child did not exit before cleanup deadline')); }, milliseconds);
        function onExit(code, signal) { clearTimeout(timer); resolve({ code, signal }); }
        child.once('exit', onExit);
    });
}

async function hostExitMarker(file) {
    for (let attempt = 0; attempt < 80; attempt++) {
        if (fs.existsSync(file)) return JSON.parse(fs.readFileSync(file, 'utf8'));
        await new Promise(resolve => setTimeout(resolve, 25));
    }
    throw new Error('owned tsserver did not record actual exit after TSLS shutdown');
}

const stubTs = { sys: { useCaseSensitiveFileNames: true, require() { throw new Error('unsafe authority'); }, importPlugin() { throw new Error('unsafe authority'); } } };

async function eventually(check, description) {
    const deadline = Date.now() + 4000;
    while (!check()) {
        assert.ok(Date.now() < deadline, description);
        await new Promise(resolve => setTimeout(resolve, 20));
    }
}

test('trusted library ancestor existence probes stay hidden while external reads fail', t => {
    const f = fixture(t);
    const boundary = createHost(stubTs, f.manifest);
    for (let parent = path.dirname(f.manifest.library); ; parent = path.dirname(parent)) {
        assert.equal(boundary.host.directoryExists(parent), false, parent);
        if (path.dirname(parent) === parent) break;
    }
    boundary.assertHealthy();
    const external = f.write('trusted/sibling.d.ts', 'declare const unsafe: number;');
    assert.throws(() => boundary.host.readFile(external), /read outside trusted roots/);
    assert.throws(() => boundary.assertHealthy(), /read outside trusted roots/);
});

test('source includes retain generated declarations and hide unknown configs', { skip: !runtimePath }, t => {
    const f = fixture(t);
    const ts = require(fs.realpathSync(runtimePath));
    const declaration = f.write('workspace/build/types/generated.d.ts', 'declare const generated: number;');
    f.write('workspace/build/tsconfig.hidden.json', '{"compilerOptions":{"plugins":[{}]}}');
    const boundary = createHost(ts, f.manifest);
    assert.deepEqual(boundary.host.readDirectory(f.root, ['.d.ts', '.json'], undefined, ['build/**/*']), [declaration]);
    assert.equal(boundary.host.readFile(path.join(f.root, 'build/tsconfig.hidden.json')), undefined);
    boundary.assertHealthy();
});

test('internal pnpm type directory links survive enumeration without following external links or cycles', { skip: !runtimePath || process.platform === 'win32' }, t => {
    const f = fixture(t);
    const ts = require(fs.realpathSync(runtimePath));
    f.write('workspace/node_modules/.pnpm/types-fixture/node_modules/@types/fixture/index.d.ts', 'declare const linkedType: number;');
    const types = path.join(f.root, 'node_modules/@types');
    fs.mkdirSync(types);
    const target = path.join(f.root, 'node_modules/.pnpm/types-fixture/node_modules/@types/fixture');
    fs.symlinkSync(target, path.join(types, 'fixture'), 'dir');
    fs.symlinkSync(types, path.join(types, 'cycle'), 'dir');
    const outside = f.write('outside/types/index.d.ts', 'declare const externalType: number;');
    fs.symlinkSync(path.dirname(outside), path.join(types, 'external'), 'dir');
    fs.symlinkSync('/missing/native.dylib', path.join(types, 'native.dylib'));
    const boundary = createHost(ts, f.manifest);
    assert.deepEqual(boundary.host.getDirectories(types), ['cycle', 'fixture']);
    assert.deepEqual(boundary.host.readDirectory(types, ['.d.ts'], undefined, ['**/*']), [path.join(types, 'fixture/index.d.ts')]);
    boundary.assertHealthy();
    assert.throws(() => boundary.host.readFile(path.join(types, 'external/index.d.ts')), /symlink escapes/);
});

test('host omits execution authority and freezes validated configuration reads', t => {
    const f = fixture(t);
    const config = f.config('tsconfig.json', '{"compilerOptions":{"strict":true}}');
    const data = f.write('workspace/src/data.json', '{"value":1}');
    const boundary = createHost(stubTs, f.manifest);
    assert.equal(boundary.host.require, undefined);
    assert.equal(boundary.host.importPlugin, undefined);
    assert.equal(boundary.host.getEnvironmentVariable('NODE_PATH'), '');
    fs.writeFileSync(config, '{"compilerOptions":{"plugins":[{"name":"evil"}]}}');
    assert.equal(boundary.host.readFile(config), f.manifest.files[0].text);
    assert.equal(boundary.host.readFile(data), '{"value":1}');
    const nested = f.write('workspace/nested/tsconfig.json', '{"compilerOptions":{"plugins":[{}]}}');
    const parent = f.write('tsconfig.json', '{"compilerOptions":{"plugins":[{}]}}');
    for (const hidden of [nested, parent]) {
        assert.equal(boundary.host.fileExists(hidden), false);
        assert.equal(boundary.host.readFile(hidden), undefined);
    }
    boundary.assertHealthy();
});

test('source reads, discovery and realpath refuse symlink escapes with sticky failure', { skip: process.platform === 'win32' }, t => {
    for (const api of ['readFile', 'fileExists', 'directoryExists', 'realpath']) {
        const f = fixture(t);
        const external = f.write(`outside-${api}/target.ts`, 'export const marker = 1;');
        const link = path.join(f.root, 'escape');
        fs.symlinkSync(path.dirname(external), link, 'dir');
        const boundary = createHost(stubTs, f.manifest);
        const target = api === 'directoryExists' ? link : path.join(link, 'target.ts');
        assert.throws(() => boundary.host[api](target), /symlink escapes/);
        assert.throws(() => boundary.assertHealthy(), /symlink escapes/);
        assert.match(fs.readFileSync(f.manifest.violation, 'utf8'), /symlink escapes/);
    }
});

test('explicit external source probes fail instead of looking like missing symbols', t => {
    for (const api of ['readFile', 'fileExists', 'directoryExists']) {
        const f = fixture(t);
        const external = f.write(`external-${api}/source.ts`, 'export const marker = 1;');
        const boundary = createHost(stubTs, f.manifest);
        const target = api === 'directoryExists' ? path.dirname(external) : external;
        assert.throws(() => boundary.host[api](target), /outside trusted roots/);
        assert.throws(() => boundary.assertHealthy(), /outside trusted roots/);
    }
    const f = fixture(t);
    const boundary = createHost(stubTs, f.manifest);
    assert.equal(boundary.host.fileExists(path.join(f.directory, 'node_modules/package/index.d.ts')), false);
    assert.equal(boundary.host.directoryExists(path.join(f.directory, 'node_modules/package')), false);
    boundary.assertHealthy();
});

test('missing source probes and watchers cannot hide behind an escaping directory link', { skip: process.platform === 'win32' }, t => {
    for (const api of ['fileExists', 'watchFile']) {
        const f = fixture(t);
        const outside = path.join(f.directory, 'outside');
        fs.mkdirSync(outside);
        fs.symlinkSync(outside, path.join(f.root, 'escape'), 'dir');
        const boundary = createHost(stubTs, f.manifest);
        assert.throws(() => boundary.host[api](path.join(f.root, 'escape/missing.ts'), () => {}), /symlink escapes/);
    }
});

test('missing source watchers report a newly created file', { timeout: 5000 }, async t => {
    const f = fixture(t);
    const boundary = createHost(stubTs, f.manifest);
    const source = path.join(f.root, 'created.ts');
    const event = new Promise(resolve => {
        const watcher = boundary.host.watchFile(source, (file, kind) => { if (kind === 0) resolve(file); });
        t.after(() => watcher.close());
    });
    // Let the polling watcher establish its missing-file baseline.
    await new Promise(resolve => setTimeout(resolve, 50));
    fs.writeFileSync(source, 'export {};');
    assert.equal(await event, source);
    boundary.assertHealthy();
});

test('directory watchers report dependency and generated declaration changes', { timeout: 6000 }, async t => {
    const f = fixture(t);
    const dependency = f.write('workspace/node_modules/package/index.d.ts', 'export const value: 1;');
    const generated = f.write('workspace/build/generated.d.ts', 'declare const value: 1;');
    const boundary = createHost(stubTs, f.manifest);
    const seen = new Set();
    const watcher = boundary.host.watchDirectory(f.root, changed => seen.add(changed), true);
    f.beforeCleanup.push(() => watcher.close());
    await new Promise(resolve => setTimeout(resolve, 75));
    fs.writeFileSync(dependency, 'export const value: 2;');
    fs.writeFileSync(generated, 'declare const value: 2;');
    await eventually(() => seen.has(dependency) && seen.has(generated), `missing dependency/build watch events: ${[...seen]}`);
    boundary.assertHealthy();
});

test('unsupported recursive watching uses real bounded nonrecursive watchers for new directories', { timeout: 20000 }, async t => {
    const f = fixture(t);
    const dependency = f.write('workspace/node_modules/package/index.d.ts', 'export const value: 1;');
    f.write('workspace/build/placeholder', '');
    if (process.platform !== 'win32') {
        fs.symlinkSync(f.root, path.join(f.root, 'cycle'), 'dir');
        const outside = f.write('outside/keep', 'preserve');
        fs.symlinkSync(path.dirname(outside), path.join(f.root, 'external'), 'dir');
    }
    const realWatch = fs.watch.bind(fs);
    const active = new Set();
    let recursiveAttempts = 0;
    let opened = 0;
    t.mock.method(fs, 'watch', (raw, options, listener) => {
        if (options.recursive) {
            recursiveAttempts++;
            throw Object.assign(new Error('recursive watching is unavailable'), { code: 'ERR_FEATURE_UNAVAILABLE_ON_PLATFORM' });
        }
        assert.ok(raw.startsWith(f.root));
        assert.notEqual(raw, path.join(f.root, 'external'));
        const watcher = realWatch(raw, options, listener);
        opened++;
        active.add(watcher);
        watcher.once('close', () => active.delete(watcher));
        return watcher;
    });
    const boundary = createHost(stubTs, f.manifest);
    const seen = new Set();
    const watcher = boundary.host.watchDirectory(f.root, changed => seen.add(changed), true);
    f.beforeCleanup.push(() => watcher.close());
    assert.equal(recursiveAttempts, 1);
    assert.ok(opened >= 4 && opened < 10, `unexpected initial watcher count: ${opened}`);
    async function ready(directory) {
        // fs.watch may return before the native backend is listening. Confirm
        // readiness with a separate probe; each target mutation below stays single.
        const probe = path.join(directory, '.watch-ready');
        let revision = 0;
        await eventually(() => {
            if (seen.has(probe)) return true;
            fs.writeFileSync(probe, String(revision++));
            return false;
        }, `fallback watcher did not become ready: ${directory}`);
    }
    await ready(path.dirname(dependency));
    fs.writeFileSync(dependency, 'export const value: 2;');
    await eventually(() => seen.has(dependency), 'fallback missed node_modules invalidation');
    fs.mkdirSync(path.join(f.root, 'build/new/deep'), { recursive: true });
    await eventually(() => opened >= 6, 'fallback did not register new nested directories');
    await ready(path.join(f.root, 'build/new/deep'));
    const generated = f.write('workspace/build/new/deep/generated.d.ts', 'declare const generated: number;');
    await eventually(() => seen.has(generated), 'fallback missed new generated declaration');
    boundary.assertHealthy();
    watcher.close();
    await eventually(() => active.size === 0, 'fallback left native watchers open');
});

test('directory watcher permission failures remain sticky in native and fallback paths', t => {
    for (const fallback of [false, true]) {
        const f = fixture(t);
        t.mock.method(fs, 'watch', (_raw, options) => {
            if (fallback && options.recursive) throw Object.assign(new Error('unsupported recursion'), { code: 'ERR_FEATURE_UNAVAILABLE_ON_PLATFORM' });
            throw Object.assign(new Error('watch denied'), { code: 'EACCES' });
        });
        const boundary = createHost(stubTs, f.manifest);
        assert.throws(() => boundary.host.watchDirectory(f.root, () => {}, true), /directory watcher failed: EACCES/);
        assert.throws(() => boundary.assertHealthy(), /directory watcher failed: EACCES/);
        assert.match(fs.readFileSync(f.manifest.violation, 'utf8'), /watch denied/);
        t.mock.restoreAll();
    }
});

test('validated internal config aliases fail after a symlink swap', { skip: process.platform === 'win32' }, t => {
    const f = fixture(t);
    const original = f.config('base.json', '{}');
    const alias = path.join(f.root, 'alias.json');
    fs.symlinkSync(original, alias);
    f.manifest.files.push({ logical: alias, canonical: original, text: '{}' });
    const boundary = createHost(stubTs, f.manifest);
    assert.equal(boundary.host.readFile(alias), '{}');
    const next = f.write('workspace/next.json', '{}');
    fs.unlinkSync(alias);
    fs.symlinkSync(next, alias);
    assert.throws(() => boundary.host.fileExists(alias), /configuration path changed/);
});

test('pruned source queries cannot create inferred projects that bypass discovery', t => {
    const f = fixture(t);
    f.write('workspace/build/a.ts', 'export {};');
    const boundary = createHost(stubTs, f.manifest);
    assert.throws(() => boundary.checkRequest({ command: 'updateOpen', arguments: { openFiles: [{ file: path.join(f.root, 'build/a.ts') }] } }), /outside inspected/);
});

test('unrelated native symlinks are ignored by directory discovery', { skip: process.platform === 'win32' }, t => {
    const f = fixture(t);
    f.config('tsconfig.json', '{}');
    f.write('workspace/src/a.ts', 'export {};');
    f.write('workspace/.claude/scratch/placeholder', '');
    fs.symlinkSync('/missing/native.dylib', path.join(f.root, '.claude/scratch/native.dylib'));
    fs.symlinkSync('/missing/native.so', path.join(f.root, 'native.so'));
    const boundary = createHost(stubTs, f.manifest);
    assert.deepEqual(boundary.host.getDirectories(f.root), ['.claude', 'src']);
    boundary.assertHealthy();
});

test('TSLS uses the private entry for Vite references and local path aliases', { skip: !runtimePath || !languageServerPath, timeout: 20000 }, async t => {
    const f = fixture(t);
    const { pathToFileURL } = require('node:url');
    const runtime = fs.realpathSync(runtimePath);
    f.manifest.library = path.dirname(runtime);
    f.manifest.tsserver = path.join(path.dirname(runtime), 'tsserver.js');
    f.config('tsconfig.json', '{"references":[{"path":"./web"}]}');
    f.config('web/tsconfig.json', '{"references":[{"path":"./tsconfig.app.json"},{"path":"./tsconfig.node.json"}]}');
    f.config('config/base.data', '{"compilerOptions":{"strict":true,"target":"ES2020"}}');
    f.config('web/tsconfig.app.json', '{"extends":"../config/base.data","compilerOptions":{"module":"ESNext","moduleResolution":"Bundler","baseUrl":".","paths":{"@lib/*":["src/lib/*"]}},"include":["src"]}');
    f.config('web/tsconfig.node.json', '{"compilerOptions":{"module":"ESNext"},"include":["vite.config.ts"]}');
    f.write('workspace/web/vite.config.ts', 'export default {};\n');
    const target = f.write('workspace/web/src/lib/value.ts', 'export const marker = 42;\n');
    const text = "import { marker } from '@lib/value';\nmarker;\n";
    const source = f.write('workspace/web/src/app.ts', text);
    // This would be executable runtime authority if TSLS silently fell back to
    // its workspace version. The requested private package must win.
    const sentinel = path.join(f.directory, 'workspace-runtime-executed');
    f.write('workspace/node_modules/typescript/package.json', '{"version":"5.3.3"}');
    f.write('workspace/node_modules/typescript/lib/tsserver.js', `require('node:fs').writeFileSync(${JSON.stringify(sentinel)}, 'unsafe');process.exit(1);`);
    f.write('workspace/.claude/scratch/placeholder', '');
    if (process.platform !== 'win32') fs.symlinkSync('/missing/native.dylib', path.join(f.root, '.claude/scratch/native.dylib'));
    const version = JSON.parse(fs.readFileSync(path.join(path.dirname(runtime), '../package.json'), 'utf8')).version;
    f.write('private/package.json', JSON.stringify({ name: 'typescript', version, private: true }));
    const exitMarker = path.join(f.directory, 'owned-tsserver-exit.json');
    const entry = f.write('private/lib/tsserver.js', `process.on('exit', code => require('node:fs').writeFileSync(${JSON.stringify(exitMarker)}, JSON.stringify({code, pid:process.pid})));process.on('SIGTERM', () => process.exit(0));require(${JSON.stringify(HOST)}).start(require(${JSON.stringify(runtime)}), ${JSON.stringify(f.manifest)});`);
    const env = { ...process.env };
    for (const name of ['NODE_OPTIONS', 'NODE_PATH', 'TS_ETW_MODULE_PATH', 'TSS_DEBUG', 'TSS_DEBUG_BRK', 'TSS_LOG', 'TSS_TRACE']) delete env[name];
    const child = spawn(process.execPath, [fs.realpathSync(languageServerPath), '--stdio'], { cwd: f.root, env, stdio: ['pipe', 'pipe', 'pipe'] });
    let protocolExited = false;
    f.beforeCleanup.push(async () => {
        if (protocolExited) return;
        // TSLS handles SIGINT with process.exit(), whose exit hook disposes its
        // own tsserver. Signal only the retained ChildProcess; never a PID group.
        if (child.exitCode === null && child.signalCode === null) {
            if (!child.kill('SIGINT')) throw new Error('could not stop the owned TSLS child');
            try { await actualExit(child, 2000); }
            catch (error) {
                if (!child.kill('SIGKILL')) throw new Error('could not terminate the owned TSLS child after SIGINT timeout', { cause: error });
                await actualExit(child, 2000);
                throw error;
            }
        }
        assert.equal((await hostExitMarker(exitMarker)).code, 0);
    });
    let errors = '';
    child.stderr.on('data', data => { errors += data; });
    const responses = new Map();
    const pending = new Map();
    let bytes = Buffer.alloc(0);
    function send(message) {
        const body = Buffer.from(JSON.stringify(message));
        child.stdin.write(`Content-Length: ${body.length}\r\n\r\n`);
        child.stdin.write(body);
    }
    child.stdout.on('data', chunk => {
        bytes = Buffer.concat([bytes, chunk]);
        while (true) {
            const end = bytes.indexOf('\r\n\r\n');
            if (end < 0) break;
            const length = Number(/Content-Length: (\d+)/i.exec(bytes.subarray(0, end).toString())[1]);
            if (bytes.length < end + 4 + length) break;
            const message = JSON.parse(bytes.subarray(end + 4, end + 4 + length).toString());
            bytes = bytes.subarray(end + 4 + length);
            if (message.method && message.id !== undefined) {
                send({ jsonrpc: '2.0', id: message.id, result: message.method === 'workspace/configuration' ? message.params.items.map(() => ({})) : null });
            } else if (message.id !== undefined) {
                responses.set(message.id, message);
                pending.get(message.id)?.(message);
            }
        }
    });
    let sequence = 0;
    function request(method, params) {
        const id = ++sequence;
        send({ jsonrpc: '2.0', id, method, params });
        return new Promise((resolve, reject) => {
            const timer = setTimeout(() => reject(new Error(`TSLS ${method} timeout: ${errors}`)), 15000);
            pending.set(id, message => { clearTimeout(timer); pending.delete(id); resolve(message); });
            if (responses.has(id)) pending.get(id)(responses.get(id));
            child.once('exit', code => { clearTimeout(timer); reject(new Error(`TSLS exited ${code}: ${errors}`)); });
        });
    }
    const initialized = await request('initialize', {
        processId: process.pid, rootUri: pathToFileURL(f.root).href,
        workspaceFolders: [{ uri: pathToFileURL(f.root).href, name: 'fixture' }],
        capabilities: { general: { positionEncodings: ['utf-16'] }, workspace: { configuration: true } },
        initializationOptions: { plugins: [], disableAutomaticTypingAcquisition: true, preferences: { includePackageJsonAutoImports: 'off' }, tsserver: { path: entry, fallbackPath: entry, useSyntaxServer: 'never', logVerbosity: 'off' } },
    });
    assert.equal(initialized.error, undefined, JSON.stringify(initialized));
    send({ jsonrpc: '2.0', method: 'initialized', params: {} });
    send({ jsonrpc: '2.0', method: 'textDocument/didOpen', params: { textDocument: { uri: pathToFileURL(source).href, languageId: 'typescript', version: 1, text } } });
    const definition = await request('textDocument/definition', { textDocument: { uri: pathToFileURL(source).href }, position: { line: 1, character: 2 } });
    assert.equal(definition.error, undefined, JSON.stringify(definition));
    assert.ok(definition.result.some(result => (result.uri || result.targetUri) === pathToFileURL(target).href), JSON.stringify(definition));
    assert.equal(fs.existsSync(sentinel), false);
    assert.equal(fs.existsSync(f.manifest.violation), false, errors);
    await request('shutdown', null);
    send({ jsonrpc: '2.0', method: 'exit', params: null });
    const exited = await actualExit(child, 2000);
    assert.equal(exited.code, 0, `TSLS actual exit: ${JSON.stringify(exited)}`);
    const hostExited = await hostExitMarker(exitMarker);
    assert.equal(hostExited.code, 0, `tsserver actual exit: ${JSON.stringify(hostExited)}`);
    assert.ok(hostExited.pid > 0);
    t.diagnostic(`TSLS actual exit=${exited.code}; owned tsserver actual exit=${hostExited.code}`);
    protocolExited = true;
});

// Supply the already-selected trusted runtime explicitly. Never resolve an
// arbitrary workspace package in this test or in production.
for (const mode of ['line', 'ipc', 'plugins']) {
    const ipc = mode !== 'line';
    const name = mode === 'plugins' ? 'restricted Session cannot execute local or global-install config plugins' : `restricted Session supports ${ipc ? 'Node IPC' : 'line protocol'} and cross-file definitions`;
    test(name, { skip: !runtimePath, timeout: 15000 }, async t => {
        const f = fixture(t);
        const trusted = fs.realpathSync(runtimePath);
        assert.ok(path.isAbsolute(trusted));
        f.manifest.library = path.dirname(trusted);
        f.manifest.tsserver = path.join(path.dirname(trusted), 'tsserver.js');
        const pluginSentinel = path.join(f.directory, 'plugin-executed');
        if (mode === 'plugins') {
            // Deliberately bypass graph validation in this host unit test to
            // verify the second boundary: even a config plugin in tsserver's
            // global installation search path has no loading capability.
            f.manifest.tsserver = f.write('installed/node_modules/typescript/lib/tsserver.js', '// fixture');
            f.manifest.library = path.dirname(f.manifest.tsserver);
            const payload = `require('node:fs').writeFileSync(${JSON.stringify(pluginSentinel)}, 'unsafe');module.exports=()=>({create:info=>info.languageService});`;
            for (const location of ['installed/node_modules/unsafe-plugin', 'workspace/node_modules/unsafe-plugin']) {
                f.write(`${location}/package.json`, '{"name":"unsafe-plugin","main":"index.js"}');
                f.write(`${location}/index.js`, payload);
            }
        }
        f.config('tsconfig.json', JSON.stringify({ compilerOptions: { strict: true, target: 'ES2020', ...(mode === 'plugins' ? { noLib: true, plugins: [{ name: 'unsafe-plugin' }] } : {}) }, include: ['*.ts'] }));
        const target = f.write('workspace/a.ts', 'export const marker = 1;\n');
        const source = f.write('workspace/b.ts', "import { marker } from './a';\nmarker;\n" + (mode === 'plugins' ? '' : 'const values: Map<string, number> = new Map();\n'));
        const entry = f.write('entry.cjs', `require(${JSON.stringify(HOST)}).start(require(${JSON.stringify(trusted)}), ${JSON.stringify(f.manifest)});`);
        const child = ipc ? fork(entry, ['--useNodeIpc'], { silent: true, execArgv: [], cwd: f.root }) : spawn(process.execPath, [entry], { cwd: f.root, stdio: ['pipe', 'pipe', 'pipe'] });
        t.after(() => child.kill('SIGKILL'));
        let errors = '';
        child.stderr.on('data', data => { errors += data; });
        const messages = [];
        const listeners = new Set();
        function receive(message) {
            messages.push(message);
            for (const notify of listeners) notify();
        }
        if (ipc) child.on('message', receive);
        else {
            let bytes = Buffer.alloc(0);
            child.stdout.on('data', chunk => {
                bytes = Buffer.concat([bytes, chunk]);
                while (true) {
                    const end = bytes.indexOf('\r\n\r\n');
                    if (end < 0) break;
                    const length = Number(/Content-Length: (\d+)/i.exec(bytes.subarray(0, end).toString())[1]);
                    if (bytes.length < end + 4 + length) break;
                    receive(JSON.parse(bytes.subarray(end + 4, end + 4 + length).toString()));
                    bytes = bytes.subarray(end + 4 + length);
                    // Stock Session frames terminate with a newline.
                    while (bytes[0] === 10 || bytes[0] === 13) bytes = bytes.subarray(1);
                }
            });
        }
        function wait(seq) {
            return new Promise((resolve, reject) => {
                const timer = setTimeout(() => { listeners.delete(check); reject(new Error(`missing response ${seq}: ${errors}`)); }, 10000);
                function check() {
                    const response = messages.find(msg => msg.type === 'response' && msg.request_seq === seq);
                    if (response) { clearTimeout(timer); listeners.delete(check); resolve(response); }
                }
                listeners.add(check);
                check();
                child.once('exit', code => { clearTimeout(timer); listeners.delete(check); reject(new Error(`host exited ${code}: ${errors}`)); });
            });
        }
        function send(seq, command, args) {
            const message = { seq, type: 'request', command, arguments: args };
            if (ipc) child.send(message);
            else child.stdin.write(`${JSON.stringify(message)}\n`);
        }
        send(1, 'configure', { preferences: { includePackageJsonAutoImports: 'off' } });
        assert.equal((await wait(1)).success, true);
        send(2, 'open', { file: source, projectRootPath: f.root, fileContent: fs.readFileSync(source, 'utf8') });
        send(3, 'definition', { file: source, line: 2, offset: 2 });
        const result = await wait(3);
        assert.equal(result.success, true, JSON.stringify(result));
        assert.equal(result.body[0].file, target);
        if (mode !== 'plugins') {
            send(4, 'semanticDiagnosticsSync', { file: source });
            const diagnostics = await wait(4);
            assert.equal(diagnostics.success, true, JSON.stringify(diagnostics));
            assert.deepEqual(diagnostics.body, [], JSON.stringify(diagnostics));
        }
        assert.equal(fs.existsSync(pluginSentinel), false, 'config plugin executed');
        assert.equal(fs.existsSync(f.manifest.violation), false, errors);
    });
}
