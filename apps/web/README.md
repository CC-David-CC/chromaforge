# WebOS photo editor

Choose an image from Files, open Photo, and use Adjust to change the
preview. Export a JPEG to share the result. Save a catalog ZIP to keep
the editable settings with the original image. Reopen the catalog and
check the adjustment before discarding a working copy.

In a guest session, download the catalog and any exports you want to
keep before leaving the tab.

## Browser checks on December 15, 2026

Chromium ran the same guest workflow against a synthetic color PNG on
a desktop and an emulated 390-pixel phone. The editor rendered with
WebGL 2. The original package crashed when a minimized window sent a
zero-size canvas update. This revision skips those updates until the
editor is visible again.

| Renderer | Tested behavior |
| --- | --- |
| NVIDIA RTX PRO 6000 | Import, black and white adjustment, JPEG export, minimize, restore and catalog recovery passed. |
| SwiftShader | The same workflow passed. Wait for the main preview to refresh after the filmstrip changes. |

The software preview still showed color after 950 ms in one test. The
export was grayscale and a second run showed the adjustment after
2.4 seconds. Some controls are small in landscape and the module strip
can run past the edge. Physical phones, other GPUs, large raw files
and desktop color accuracy were outside these checks.

## Integration

WebOS packages `apps/web/webos.mjs` as `index.mjs` and
`apps/web/start.js` as `native/start.js`. The resize and layout fixes
use the existing WebAssembly module. From the repository root run
`node --experimental-vm-modules --test apps/web/webos.test.mjs` to check these browser adapters.

### Opening a catalog after export

When a saved workspace still identifies Export as its last panel,
LightCraft opens the photo in Develop. Other saved modules keep their
selection. To check this, export a black-and-white edit, save the catalog
while Export is visible, then close and reopen the ZIP through Files.
Confirm that the edited image is visible, the catalog is clean and the
original is still in the archive. Repeat in a narrow window.
