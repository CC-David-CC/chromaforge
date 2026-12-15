import * as bindings from "./lcc_web.js";

try {
  // Font-free development bundles are supported.
  const chineseFont = fetch("./app_zh_hans.otf")
    .then(async response => response.ok ? new Uint8Array(await response.arrayBuffer()) : new Uint8Array())
    .catch(() => new Uint8Array());
  // Share the compiled module with the render workers.
  const [module, font] = await Promise.all([
    WebAssembly.compileStreaming(fetch("./lcc_web_bg.wasm")),
    chineseFont,
  ]);
  globalThis.appModule = module;
  await bindings.default({ module_or_path: module });
  globalThis.app = { command: bindings.command, request: bindings.request };
  const workspace = new URLSearchParams(location.search).get("workspace");
  if (workspace === null) {
    bindings.start(font);
  } else {
    // In a minimized desktop window ResizeObserver can report 0 × 0 even
    // when the iframe has a CSS minimum size. eframe computes invalid bounds
    // at that size. Keep its last drawable frame until the next visible resize.
    // This is scoped to this editor's iframe and its single canvas.
    const canvas = document.getElementById('app_canvas');
    const Observer = globalThis.ResizeObserver;
    globalThis.ResizeObserver = class extends Observer {
      constructor(callback) {
        super((entries, observer) => {
          const drawable = entries.filter(({target, contentRect}) =>
            target !== canvas || (contentRect.width > 0 && contentRect.height > 0));
          if (drawable.length) callback(drawable, observer);
        });
      }
    };
    bindings.start_workspace(font, workspace);
    globalThis.wasmBindings = bindings;
  }
} catch (error) {
  const message = document.getElementById("app_loading");
  message.textContent = "Failed to start the editor: " + (error?.message ?? String(error));
  message.setAttribute("data-start-error", "");
}
