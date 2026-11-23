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
    bindings.start_workspace(font, workspace);
    globalThis.wasmBindings = bindings;
  }
} catch (error) {
  const message = document.getElementById("app_loading");
  message.textContent = "Failed to start the editor: " + (error?.message ?? String(error));
  message.setAttribute("data-start-error", "");
}
