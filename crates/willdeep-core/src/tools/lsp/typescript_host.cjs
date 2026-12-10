'use strict';
// This module is embedded into an owned 0700 directory. No workspace module is
// required. It intentionally does not spread ts.sys: ts.sys.require is executable
// plugin loading authority, even with allowLocalPluginLoads=false.
const fs = require('node:fs');
const path = require('node:path');
const readline = require('node:readline');
const PRUNED = new Set(['node_modules', 'target', 'dist', 'build', '.claude', '.willdeep', '.git']);
const MAX_ENTRIES = 100000;
const MAX_READ_BYTES = 8 * 1024 * 1024;
const MAX_WATCH_DIRECTORIES = 4096;
const MAX_WATCH_DEPTH = 128;
const WATCH_RESCAN_DELAY_MS = 25;

function inside(root, value) {
    const relative = path.relative(root, value);
    return relative === '' || (!relative.startsWith(`..${path.sep}`) && relative !== '..' && !path.isAbsolute(relative));
}
function configName(value) {
    return /^(tsconfig|jsconfig).*\.json$/i.test(path.basename(value));
}

function createHost(ts, manifest) {
    const root = manifest.root;
    const library = manifest.library;
    const configs = new Map();
    for (const file of manifest.files) {
        for (const name of [file.logical, file.canonical]) {
            const old = configs.get(name);
            if (old && old.text !== file.text) throw new Error('Inconsistent config aliases');
            configs.set(name, file);
        }
    }
    let failure;
    function reject(reason) {
        if (!failure) {
            failure = `TypeScript host boundary: ${reason}`;
            // This is an owned marker outside the workspace, not a server log.
            fs.writeFileSync(manifest.violation, failure, { encoding: 'utf8', flag: 'wx', mode: 0o600 });
        }
        throw new Error(failure);
    }
    function absolute(raw) {
        if (typeof raw !== 'string' || raw.includes('\0')) return reject('invalid filesystem path');
        return path.resolve(root, raw);
    }
    function scope(value) {
        return inside(root, value) ? root : inside(library, value) ? library : undefined;
    }
    function resolve(raw, reading = false) {
        const logical = absolute(raw);
        const boundary = scope(logical);
        // Parent config/module probes are ordinary compiler discovery. They
        // cannot discover or read anything outside the two pinned roots.
        if (!boundary) {
            if (reading) reject(`read outside trusted roots: ${logical}`);
            return undefined;
        }
        try {
            const canonical = fs.realpathSync(logical);
            if (!inside(boundary, canonical)) reject(`symlink escapes trusted root: ${logical}`);
            return { logical, canonical, stat: fs.statSync(canonical) };
        } catch (error) {
            if (error.code !== 'ENOENT' && error.code !== 'ENOTDIR') throw error;
            // Missing final files can still sit behind an escaping directory
            // symlink. Check the nearest existing ancestor before permitting
            // missing-file watches or optional compiler probes.
            let parent = path.dirname(logical);
            while (inside(boundary, parent)) {
                try {
                    if (!inside(boundary, fs.realpathSync(parent))) reject(`symlink escapes trusted root: ${logical}`);
                    break;
                } catch (ancestorError) {
                    if (ancestorError.code !== 'ENOENT' && ancestorError.code !== 'ENOTDIR') throw ancestorError;
                }
                const next = path.dirname(parent);
                if (next === parent) break;
                parent = next;
            }
            return undefined;
        }
    }
    function snapshot(raw) {
        const logical = absolute(raw);
        const config = configs.get(logical);
        if (!config) return undefined;
        const actual = resolve(logical, true);
        if (!actual || !actual.stat.isFile() || actual.canonical !== config.canonical) {
            reject(`validated configuration path changed: ${logical}`);
        }
        return config;
    }
    function hiddenConfig(raw) {
        // Only graph snapshots are configuration inputs. This also hides all
        // parent/nested configs added after launch, until Rust rebuilds the graph.
        return configName(raw) && !configs.has(absolute(raw));
    }
    function localLink(name) {
        try {
            const canonical = fs.realpathSync(name);
            // Enumeration does not turn unrelated external/native links into
            // input roots. Explicit probes and reads still use resolve/reject.
            const boundary = scope(name);
            if (!boundary || !inside(boundary, canonical)) return undefined;
            return fs.statSync(canonical);
        } catch (error) {
            if (['ENOENT', 'ENOTDIR', 'ELOOP'].includes(error.code)) return undefined;
            throw error;
        }
    }
    function entries(raw, reading = false) {
        const directory = resolve(raw, reading);
        if (!directory || !directory.stat.isDirectory()) return { files: [], directories: [] };
        const files = [];
        const directories = [];
        const children = fs.readdirSync(directory.canonical, { withFileTypes: true });
        if (children.length > MAX_ENTRIES) reject('directory entry limit exceeded');
        for (const child of children) {
            const name = path.join(directory.logical, child.name);
            if (hiddenConfig(name)) continue;
            const stat = child.isSymbolicLink() ? localLink(name) : child;
            // Source includes and module/type discovery have TypeScript's own
            // glob/exclude rules. Rust's config-discovery pruning is not applied
            // here: explicit build/**/*.d.ts and internal pnpm links are valid.
            if (stat?.isDirectory()) directories.push(child.name);
            else if (stat?.isFile()) files.push(child.name);
        }
        return { files: files.sort(), directories: directories.sort() };
    }
    function readable(raw) {
        if (hiddenConfig(raw)) return undefined;
        const config = snapshot(raw);
        if (config) return config.text;
        const file = resolve(raw, true);
        if (!file) return undefined;
        if (!file.stat.isFile()) return reject(`nonregular file read: ${file.logical}`);
        if (file.stat.size > MAX_READ_BYTES) return reject(`file exceeds 8 MiB: ${file.logical}`);
        const text = fs.readFileSync(file.canonical, 'utf8');
        // Check after IO too. This is a compiler host boundary, not an OS read
        // sandbox; same-user concurrent filesystem mutation is not isolated.
        const after = resolve(raw, true);
        if (!after || after.canonical !== file.canonical) reject(`file path changed during read: ${file.logical}`);
        return text;
    }
    function queryFile(raw) {
        const file = resolve(raw, true);
        if (!file || !file.stat.isFile() || !inside(root, file.canonical)) reject('opened source is not a regular workspace file');
        for (const name of [file.logical, file.canonical]) {
            if (path.relative(root, name).split(path.sep).some(part => PRUNED.has(part))) {
                reject(`opened source is outside inspected directories: ${name}`);
            }
        }
    }
    const noopWatcher = { close() {} };
    function watchDirectory(raw, callback, recursive) {
        const directory = resolve(raw);
        if (!directory || !directory.stat.isDirectory()) return noopWatcher;
        let native;
        let timer;
        let closed = false;
        const watchers = new Map();
        function close() {
            closed = true;
            clearTimeout(timer);
            native?.close();
            for (const item of watchers.values()) item.watcher.close();
            watchers.clear();
        }
        function fail(error) {
            close();
            reject(`directory watcher failed: ${error.code || 'error'}: ${error.message}`);
        }
        function notify(base, name) {
            const actual = resolve(raw);
            if (actual && actual.canonical !== directory.canonical) reject(`watched directory path changed: ${directory.logical}`);
            const watched = resolve(base.logical);
            if (watched && watched.canonical !== base.canonical) reject(`watched directory path changed: ${base.logical}`);
            const changed = name == null ? base.logical : absolute(path.join(base.logical, String(name)));
            if (!scope(changed) || !inside(directory.logical, changed)) reject(`watch event escaped trusted roots: ${changed}`);
            if (configs.has(changed) || hiddenConfig(changed)) return;
            try {
                if (fs.lstatSync(changed).isSymbolicLink() && !localLink(changed)) return;
            } catch (error) {
                if (error.code !== 'ENOENT' && error.code !== 'ENOTDIR') throw error;
            }
            resolve(changed);
            callback(changed);
        }
        function schedule() {
            if (closed || timer) return;
            timer = setTimeout(() => {
                timer = undefined;
                try { refresh(); } catch (error) { fail(error); }
            }, WATCH_RESCAN_DELAY_MS);
            timer.unref();
        }
        function refresh() {
            const wanted = new Map();
            const pending = [{ logical: directory.logical, depth: 0 }];
            let remaining = MAX_ENTRIES;
            while (pending.length) {
                const item = pending.pop();
                const current = resolve(item.logical, true);
                if (!current || !current.stat.isDirectory() || wanted.has(current.canonical)) continue;
                if (item.depth > MAX_WATCH_DEPTH || wanted.size >= MAX_WATCH_DIRECTORIES) reject('recursive directory watcher exceeds directory/depth limit');
                wanted.set(current.canonical, current);
                const children = entries(current.logical, true);
                remaining -= children.files.length + children.directories.length;
                if (remaining < 0) reject('recursive directory watcher exceeds 100000 entries');
                for (const name of children.directories) pending.push({ logical: path.join(current.logical, name), depth: item.depth + 1 });
            }
            for (const [canonical, item] of watchers) {
                if (wanted.get(canonical)?.logical !== item.logical) {
                    item.watcher.close();
                    watchers.delete(canonical);
                }
            }
            for (const [canonical, item] of wanted) {
                if (watchers.has(canonical)) continue;
                try {
                    const watcher = fs.watch(item.logical, { persistent: false, recursive: false }, (_event, name) => {
                        if (closed) return;
                        schedule();
                        try { notify(item, name); } catch (error) { fail(error); }
                    });
                    watcher.on('error', fail);
                    watchers.set(canonical, { ...item, watcher });
                } catch (error) {
                    if (error.code !== 'ENOENT' && error.code !== 'ENOTDIR') throw error;
                    // A directory disappeared between enumeration and watch.
                    // Invalidate the root and retry on the next parent event.
                    callback(directory.logical);
                }
            }
        }
        try {
            native = fs.watch(directory.logical, { persistent: false, recursive: !!recursive }, (_event, name) => {
                if (closed) return;
                try { notify(directory, name); } catch (error) { fail(error); }
            });
            native.on('error', fail);
        } catch (error) {
            if (!recursive || error.code !== 'ERR_FEATURE_UNAVAILABLE_ON_PLATFORM') fail(error);
            try { refresh(); } catch (fallbackError) { fail(fallbackError); }
        }
        return { close };
    }
    const host = {
        args: [],
        newLine: '\n',
        useCaseSensitiveFileNames: ts.sys.useCaseSensitiveFileNames,
        write: text => process.stdout.write(text),
        writeOutputIsTTY: () => false,
        readFile: readable,
        fileExists(raw) {
            if (hiddenConfig(raw)) return false;
            if (snapshot(raw)) return true;
            const logical = absolute(raw);
            // Ancestor node_modules probes are normal Node resolution. An
            // explicit relative source escape is not such an optional probe.
            if (!scope(logical) && /\.[cm]?[jt]sx?$/i.test(logical) && !logical.split(path.sep).includes('node_modules')) {
                reject(`source probe outside trusted roots: ${logical}`);
            }
            return resolve(raw)?.stat.isFile() || false;
        },
        directoryExists(raw) {
            const logical = absolute(raw);
            if (!scope(logical) && !inside(logical, root) && !inside(logical, library) && !logical.split(path.sep).includes('node_modules')) {
                reject(`directory probe outside trusted roots: ${logical}`);
            }
            return resolve(raw)?.stat.isDirectory() || false;
        },
        getDirectories: raw => entries(raw, true).directories,
        readDirectory(raw, extensions, excludes, includes, depth) {
            let remaining = MAX_ENTRIES;
            return ts.matchFiles(absolute(raw), extensions, excludes, includes,
                host.useCaseSensitiveFileNames, root, depth, directory => {
                    const result = entries(directory, true);
                    remaining -= result.files.length + result.directories.length;
                    if (remaining < 0) reject('source discovery exceeds 100000 entries');
                    return result;
                }, host.realpath);
        },
        realpath(raw) { return resolve(raw)?.canonical || absolute(raw); },
        getCurrentDirectory: () => root,
        getExecutingFilePath: () => manifest.tsserver,
        getEnvironmentVariable: () => '',
        getModifiedTime(raw) { return resolve(raw)?.stat.mtime; },
        getFileSize(raw) { return resolve(raw)?.stat.size || 0; },
        writeFile() { reject('server file writes are disabled'); },
        createDirectory() { reject('server directory creation is disabled'); },
        exit: code => process.exit(code),
        resolvePath: absolute,
        setTimeout, clearTimeout, setImmediate, clearImmediate,
        watchFile(raw, callback) {
            const logical = absolute(raw);
            if (configs.has(logical) || hiddenConfig(raw) || !scope(logical)) return noopWatcher;
            const file = resolve(raw);
            const listener = (current, previous) => {
                const actual = resolve(raw);
                if (file && actual && actual.canonical !== file.canonical) reject(`watched file path changed: ${logical}`);
                if (current.mtimeMs !== previous.mtimeMs || current.nlink !== previous.nlink) {
                    callback(raw, current.nlink === 0 ? 2 : previous.nlink === 0 ? 0 : 1);
                }
            };
            // watchFile supports initially missing paths. Ignoring those would
            // leave cached unresolved imports stale after a source is created.
            fs.watchFile(logical, { persistent: false, interval: 500 }, listener);
            return { close: () => fs.unwatchFile(logical, listener) };
        },
        watchDirectory,
    };
    return {
        host,
        reject,
        assertHealthy() { if (failure) throw new Error(failure); },
        checkRequest(request) {
            if (request.command === 'open') queryFile(request.arguments.file);
            if (request.command === 'updateOpen') {
                for (const file of request.arguments?.openFiles || []) queryFile(file.file);
                for (const file of request.arguments?.changedFiles || []) queryFile(file.fileName);
            }
            // External projects and plugin configuration are not used by TSLS
            // queries and would introduce an unvalidated config input channel.
            if (['openExternalProject', 'openExternalProjects', 'configurePlugin'].includes(request.command)) {
                reject(`unsupported command: ${request.command}`);
            }
        },
    };
}

function start(ts, manifest) {
    if (typeof ts.server?.Session !== 'function' || typeof ts.matchFiles !== 'function' || !ts.server.nullTypingsInstaller) {
        throw new Error('Trusted TypeScript runtime lacks the restricted Session API');
    }
    // TSLS may construct NODE_PATH for its fork. All requires in this module are
    // builtin or the absolute runtime loaded by the generated entry point.
    for (const name of ['NODE_OPTIONS', 'NODE_PATH', 'TS_ETW_MODULE_PATH', 'TSS_DEBUG', 'TSS_DEBUG_BRK', 'TSS_LOG', 'TSS_TRACE']) delete process.env[name];
    const boundary = createHost(ts, manifest);
    if (manifest.version && ts.version !== manifest.version) boundary.reject('trusted runtime version differs from its pinned package manifest');
    const ipc = process.argv.includes('--useNodeIpc');
    if (ipc && typeof process.send !== 'function') throw new Error('Node IPC channel is unavailable');
    const logger = { close() {}, hasLevel: () => false, loggingEnabled: () => false, perftrc() {}, info() {}, msg() {}, startGroup() {}, endGroup() {}, getLogFileName: () => undefined };
    class RestrictedSession extends ts.server.Session {
        writeMessage(message) {
            if (ipc) process.send(message);
            else super.writeMessage(message);
        }
        parseMessage(message) { return ipc ? message : super.parseMessage(message); }
        toStringMessage(message) { return ipc ? JSON.stringify(message) : super.toStringMessage(message); }
        exit() { process.exit(0); }
    }
    const session = new RestrictedSession({
        host: boundary.host,
        cancellationToken: { isCancellationRequested: () => false, setRequest() {}, resetRequest() {} },
        useSingleInferredProject: false,
        useInferredProjectPerProjectRoot: true,
        typingsInstaller: ts.server.nullTypingsInstaller,
        byteLength: Buffer.byteLength,
        hrtime: process.hrtime,
        logger, canUseEvents: true,
        globalPlugins: [], pluginProbeLocations: [], allowLocalPluginLoads: false,
        typesMapLocation: undefined,
    });
    function fatal(error) {
        try { boundary.reject(error.message); } catch (_) { /* Sticky marker already persisted. */ }
        process.stderr.write(`Restricted TypeScript host failed: ${error.message}\n`);
        process.exit(1);
    }
    function onMessage(input) {
        try {
            boundary.assertHealthy();
            const request = ipc ? input : JSON.parse(input);
            boundary.checkRequest(request);
            session.onMessage(input);
            boundary.assertHealthy();
        } catch (error) { fatal(error); }
    }
    process.on('uncaughtException', fatal);
    process.on('unhandledRejection', fatal);
    if (ipc) {
        process.on('message', onMessage);
        process.on('disconnect', () => process.exit(0));
    } else {
        const lines = readline.createInterface({ input: process.stdin });
        lines.on('line', line => { if (line.trim()) onMessage(line.trim()); });
        lines.on('close', () => process.exit(0));
    }
}

module.exports = { createHost, start };
