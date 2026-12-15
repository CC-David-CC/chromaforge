const digest = /^[a-f0-9]{64}$/;
const extension = '.zip';
const maxBytes = 128 * 1024 * 1024;

function create(tag, properties) {
  return Object.assign(document.createElement(tag), properties);
}

function filePath(value, suffixes) {
  const path = String(value).replace(/^\//, '');
  if (!suffixes.some(suffix => path.toLowerCase().endsWith(suffix)) ||
      path.split('/').some(part => !part || part === '.' || part === '..' || /[\\\x00-\x1f]/.test(part))) {
    throw Error('Choose a supported file in your workspace.');
  }
  return path;
}

function baseName(path) {
  return path.split('/').at(-1);
}

// Fit the editor's native menus, controls and image area into compact windows.
// A zero here means that the desktop temporarily hid or minimized the window.
export function fittedSize(width, height) {
  if (!(width >= 1 && height >= 1 && Number.isFinite(width + height))) return null;
  const scale = Math.min(1, width / 620, height / 510);
  return {width: Math.round(width / scale), height: Math.round(height / scale), scale};
}

export function mount(host) {
  const owner = host.storage.workspaceOwner();
  const session = host.session();
  const abort = new AbortController();
  const {signal} = abort;
  const element = create('section', {className:'window-content binary-studio'});
  const styles = create('link', {rel:'stylesheet', href:new URL('./workspace.css', import.meta.url).href});
  const tools = create('div', {className:'binary-studio-tools'});
  const view = create('iframe', {className:'binary-studio-native', title:'Photo catalog'});
  const status = create('p', {className:'binary-studio-status', textContent:'Opening photo catalog…'});
  status.setAttribute('role', 'status');
  const stage = create('div');
  Object.assign(stage.style, {position:'relative', overflow:'hidden'});
  Object.assign(view.style, {position:'absolute', top:'0', left:'0', transformOrigin:'top left'});
  stage.append(view);
  element.append(styles, tools, stage, status);
  let context, scope, bridge, binding, pending, unregister, poll;
  let initialized = false;
  let paused = false;

  let compact = false;
  const narrowActions = [];
  const sizing = new ResizeObserver(([{contentRect: {width, height}}]) => {
    const size = fittedSize(width, height);
    if (!size) return;
    compact = width < 800 || height < 470;
    for (const button of narrowActions) button.hidden = !compact;
    Object.assign(view.style, {
      width:size.width + 'px', height:size.height + 'px', transform:'scale(' + size.scale + ')',
    });
  });
  sizing.observe(stage);

  function check() {
    if (signal.aborted || host.signal?.aborted || session !== host.session() ||
        owner !== host.storage.workspaceOwner() || !context?.valid()) {
      throw new DOMException('This Files session ended.', 'AbortError');
    }
  }

  function controls() {
    const blocked = !initialized || !bridge || Boolean(pending) || paused;
    view.inert = blocked;
    for (const button of tools.children) button.disabled = blocked;
  }

  function notify(message) {
    status.textContent = message;
  }

  function invoke(action) {
    if (!initialized || pending || paused || signal.aborted) return;
    pending = Promise.resolve().then(action);
    controls();
    pending.catch(error => {
      if (signal.aborted || error?.name === 'AbortError') return;
      notify(error?.status === 409
        ? 'This file changed in Files. Use Save As to keep your edits.'
        : error?.message || String(error));
    }).finally(() => {
      pending = null;
      controls();
    });
  }

  // Use the same module, panel and export commands as the native editor.
  async function develop(showTools, automatic = false) {
    const editor = bridge;
    let {ui} = await editor.request('ui.inspect', {});
    check();
    if (ui.module !== 'develop') {
      // Export is a transient task. A save just after leaving it may still
      // capture that panel while the native editor persists the view.
      if (automatic && ui.module !== 'export') return;
      await editor.command('module.develop', '{}');
      ({ui} = await editor.request('ui.inspect', {}));
      check();
    }
    if (automatic && !compact) return;
    const visible = ui.rightEdge && !ui.rightCollapsed && ui.right !== 'none';
    if (visible !== showTools) await editor.command('view.rightPanel', '{}');
    if (!automatic) notify(showTools ? 'Adjust the photo using the right panel.' : 'Photo view');
  }

  async function exportPhoto() {
    const {export: settings} = await bridge.request('ui.inspect', {});
    check();
    // Browser downloads need a logical folder, even though no native picker is available.
    if (!settings.last?.dir) await bridge.command('app.exportFolder', '{"dir":"Downloads"}');
    await bridge.command('module.export', '{}');
    notify('Choose export settings, then Export. Your browser handles the download.');
  }

  async function startEditor(identity) {
    const url = new URL('./native/index.html', import.meta.url);
    url.searchParams.set('workspace', scope);
    if (identity) url.searchParams.set('catalog', identity);
    bridge = null;
    view.src = url.href;
    const deadline = performance.now() + 90000;
    while (performance.now() < deadline) {
      check();
      if (view.contentWindow?.location.href === url.href) {
        const failure = view.contentDocument.querySelector('[data-start-error], #app_blocking');
        if (failure) throw Error(failure.textContent);
        const editor = view.contentWindow.wasmBindings;
        if (editor?.workspace_ready()) {
          const project = editor.project_identity();
          if (identity && project !== identity) throw Error('The restored catalog could not be loaded.');
          bridge = editor;
          if (compact || identity) await develop(false, true);
          return;
        }
      }
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    throw Error('The catalog editor took too long to start.');
  }

  function bind(path, sha256) {
    check();
    if (!digest.test(sha256)) throw Error('Files did not confirm the catalog revision.');
    host.desktop.updateAccountFileBinding(host.w, {owner, path, sha256});
    binding = {path, sha256};
  }

  async function read(path) {
    check();
    const file = await context.files.read(path, {signal});
    check();
    if (!digest.test(file.sha256)) throw Error('Files did not confirm the file revision.');
    if (!file.data.byteLength || file.data.byteLength > maxBytes) throw Error('Choose a file up to 128 MiB.');
    return file;
  }

  async function load(path, expected) {
    const file = await read(path);
    if (expected && file.sha256 !== expected) throw Error('The catalog changed in Files. Open its current revision.');
    const identity = await bridge.open_project(new Blob([file.data], {type:'application/zip'}));
    check();
    await startEditor(identity);
    bind(path, file.sha256);
    notify('Opened ' + baseName(path));
  }

  async function open() {
    check();
    if (bridge.project_dirty() && !await host.ui.confirm('Switch catalogs with unsaved Files changes?', {confirmLabel:'Open', signal})) return;
    const picked = await host.storage.pickWorkspaceFile({extensions:[extension], signal});
    if (picked) await load(filePath(picked, [extension]));
  }

  async function importPhoto() {
    check();
    const extensions = [...new Set(bridge.import_extensions().toLowerCase().split(',').filter(suffix => suffix.startsWith('.')))];
    const picked = await host.storage.pickWorkspaceFile({extensions, signal});
    if (!picked) return;
    const path = filePath(picked, extensions);
    const file = await read(path);
    const name = baseName(path);
    const added = await bridge.import_photo(name, new Uint8Array(file.data));
    check();
    if (compact && added) await develop(false, true);
    notify(added ? 'Imported ' + name : name + ' is already in the catalog.');
  }

  async function save(saveAs) {
    check();
    let path = binding?.path;
    if (saveAs || !path) {
      const folder = await host.storage.pickWorkspaceFile({foldersOnly:true, signal});
      if (!folder) return;
      const chosen = await host.ui.prompt('File name', {
        title:'Save photo catalog', value:path ? baseName(path) : 'Photo Catalog.zip', confirmLabel:'Save', signal,
      });
      if (chosen == null) return;
      let name = chosen.trim();
      if (!name || /[/\\\x00-\x1f]/.test(name) || name === '.' || name === '..') throw Error('Enter one catalog name.');
      if (!name.toLowerCase().endsWith(extension)) name += extension;
      path = filePath((folder === '/' ? '' : folder + '/') + name, [extension]);
    }
    check();
    notify('Preparing catalog and originals…');
    const snapshot = await bridge.project_snapshot();
    check();
    const data = new Blob([snapshot.blob], {type:'application/zip'});
    if (!data.size || data.size > maxBytes) throw Error('The catalog must fit within the 128 MiB Files limit.');
    const receipt = await context.files.write(path, data, path === binding?.path ? binding.sha256 : null, {signal});
    bind(path, receipt.sha256);
    const clean = bridge.project_saved(snapshot.revision);
    notify('Saved ' + baseName(path) + (clean ? '' : ' · New catalog edits are unsaved in Files'));
  }

  const actions = {open, import:importPhoto, save:() => save(false), 'save-as':() => save(true)};
  for (const [label, action, smallOnly] of [
    ['Open catalog', open], ['Import photo', importPhoto], ['Save', actions.save], ['Save As', actions['save-as']],
    ['Photo', () => develop(false), true], ['Adjust', () => develop(true), true], ['Export photo', exportPhoto],
  ]) {
    const button = create('button', {type:'button', textContent:label});
    button.addEventListener('click', () => invoke(action), {signal});
    if (smallOnly) {
      button.hidden = true;
      narrowActions.push(button);
    }
    tools.append(button);
  }
  controls();

  const ready = (async () => {
    context = await host.storage.workspaceFileContext();
    check();
    if (typeof owner !== 'string' || context.owner !== owner) throw Error('This editor belongs to another Files workspace.');
    const hash = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(JSON.stringify([location.origin, owner])));
    scope = Array.from(new Uint8Array(hash), byte => byte.toString(16).padStart(2, '0')).join('');
    await startEditor();
    const file = host.w.launchContext;
    if (file) {
      if (file.storage !== 'account' || file.owner !== owner) throw Error('Open a catalog from your Files.');
      await load(filePath(file.path, [extension]), file.restore ? null : file.sha256);
    } else notify('Photo catalog is ready.');
    unregister = context.registerFileWriter?.(async () => {
      if (pending) await pending;
      check();
      if (bridge?.project_dirty()) throw Error('Save the catalog in Files before transferring Files.');
      paused = true;
      controls();
      return () => { paused = false; controls(); };
    });
    initialized = true;
    controls();
    poll = setInterval(() => {
      if (pending || paused || !bridge || signal.aborted) return;
      try {
        check();
        const action = actions[bridge.take_file_request()];
        if (typeof action === 'function') invoke(action);
      } catch (error) {
        if (error?.name !== 'AbortError') notify(error?.message || String(error));
      }
    }, 125);
  })();
  ready.catch(error => { if (!signal.aborted) notify(error?.message || String(error)); });

  return {
    element,
    ready,
    focus:() => view.focus(),
    inspect:() => ({path:binding?.path ?? null, dirty:bridge?.project_dirty() ?? false}),
    async requestClose() {
      if (pending) await pending.catch(() => {});
      return !bridge?.project_dirty() ||
        host.ui.confirm('Close with catalog changes that have not been saved in Files?', {confirmLabel:'Close', signal});
    },
    dispose() {
      sizing.disconnect();
      abort.abort();
      clearInterval(poll);
      unregister?.();
    },
  };
}
