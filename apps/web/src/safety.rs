//! Keeping a library in the browser safe: notices the user must see (a failed save, storage the
//! browser may evict, a file that couldn't be stored), one tab at a time per library, a message
//! instead of a dead page after a panic, and backup / restore of the whole library
//! ([`crate::backup`]).

use std::cell::RefCell;
use std::collections::HashMap;

use js_sys::{Reflect, Uint8Array};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

use crate::backend::Backend;
use crate::backup::{
    ACTIVE_LIBRARY, README, ZipWriter, data_offset, find_central, original_entry, parse_central, restore_plan, restored_dir_name, tail_len,
    valid_hash, verify, verify_original,
};
use crate::files::{Files, LIBRARY_FILES};
use crate::store::storage_key;

thread_local! {
    /// Messages for the user, shown by the app on its next frame.
    static NOTICES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Queue a message for the user (shown for several seconds; also logged).
pub fn notice(text: impl Into<String>) {
    let text = text.into();
    log::warn!("{text}");
    NOTICES.with(|n| n.borrow_mut().push(text));
    crate::web::request_repaint();
}

/// Messages queued since the last call.
pub fn take_notices() -> Vec<String> {
    NOTICES.with(|n| std::mem::take(&mut *n.borrow_mut()))
}

fn document() -> Option<web_sys::Document> {
    web_sys::window()?.document()
}

/// Ask the user (the browser's own confirm box). `false` when it can't be shown.
pub fn confirm(text: &str) -> bool {
    web_sys::window().and_then(|w| w.confirm_with_message(text).ok()).unwrap_or(false)
}

/// Cover the page with a message (the app can't continue, or must not start).
pub fn show_blocking(text: &str) {
    let Some(doc) = document() else { return };
    let el = match doc.get_element_by_id("app_blocking") {
        Some(el) => el,
        None => {
            let Ok(el) = doc.create_element("div") else { return };
            el.set_id("app_blocking");
            if let Some(body) = doc.body() {
                let _ = body.append_child(&el);
            }
            el
        }
    };
    el.set_text_content(Some(text));
    if let Some(loading) = doc.get_element_by_id("app_loading") {
        loading.remove();
    }
}

/// `panic = "abort"` on wasm: a panic ends the module. Say so on the page instead of leaving a
/// frozen canvas, and say that the stored library is intact.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let msg = match (info.payload().downcast_ref::<&str>(), info.payload().downcast_ref::<String>()) {
            (Some(s), _) => (*s).to_string(),
            (_, Some(s)) => s.clone(),
            _ => "unknown error".into(),
        };
        let at = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        log::error!("{} panicked{at}: {msg}", lcc_brand::DISPLAY_NAME);
        show_blocking(&format!(
            "{app} stopped after an internal error:\n{msg}\n\nThe library saved in this browser is kept. Reload the page to continue.\n\
             If it happens again right away, a photo may be the cause: reload with ?workers=0 or report the error.",
            app = lcc_brand::DISPLAY_NAME
        ));
    }));
}

/// The name of the lock that keeps a library to one tab.
const TAB_LOCK: &str = crate::legacy::TAB_LOCK;

/// Hold the library lock for as long as this page lives (Web Locks API). `Some(true)`: ours;
/// `Some(false)`: another tab of this site has it; `None`: the browser can't tell (no Web Locks, or
/// it refused the request).
pub async fn acquire_tab_lock(namespace: Option<&str>) -> Option<bool> {
    let nav = Reflect::get(&js_sys::global(), &"navigator".into()).ok()?;
    let locks = Reflect::get(&nav, &"locks".into()).ok().filter(|l| !l.is_undefined() && !l.is_null())?;
    let request: js_sys::Function = Reflect::get(&locks, &"request".into()).ok()?.dyn_into().ok()?;
    let opts = js_sys::Object::new();
    Reflect::set(&opts, &"ifAvailable".into(), &true.into()).ok()?;
    let granted = js_sys::Promise::new(&mut |resolve, reject| {
        let cb = Closure::once_into_js(move |lock: JsValue| -> JsValue {
            let ours = !lock.is_null() && !lock.is_undefined();
            let _ = resolve.call1(&JsValue::NULL, &ours.into());
            // keep the lock until the page goes away: a promise that never settles
            if ours { js_sys::Promise::new(&mut |_, _| {}).into() } else { JsValue::NULL }
        });
        // a refused request never calls `cb`: settle with its error instead of waiting forever
        match request.call3(&locks, &namespace.unwrap_or(TAB_LOCK).into(), &opts, &cb) {
            Ok(pending) => {
                let catch = Reflect::get(&pending, &"catch".into()).ok().and_then(|c| c.dyn_into::<js_sys::Function>().ok());
                if let Some(catch) = catch {
                    let _ = catch.call1(&pending, &reject);
                }
            }
            Err(e) => {
                let _ = reject.call1(&JsValue::NULL, &e);
            }
        }
    });
    match JsFuture::from(granted).await {
        Ok(v) => Some(v.is_truthy()),
        Err(e) => {
            log::warn!("Web Locks request failed, starting without the one-tab guard: {e:?}");
            None
        }
    }
}

/// Offer a blob as a download named `name`.
pub fn download_blob(name: &str, blob: &web_sys::Blob) -> Result<(), String> {
    let e = |e: JsValue| format!("download failed: {e:?}");
    let url = web_sys::Url::create_object_url_with_blob(blob).map_err(e)?;
    let doc = document().ok_or("no document")?;
    let a: web_sys::HtmlAnchorElement = doc.create_element("a").map_err(e)?.unchecked_into();
    a.set_href(&url);
    a.set_download(name);
    a.click();
    // revoke once the download has started
    let revoke = Closure::once_into_js(move || {
        let _ = web_sys::Url::revoke_object_url(&url);
    });
    if let Some(w) = web_sys::window() {
        let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(revoke.unchecked_ref(), 60_000);
    }
    Ok(())
}

/// File ▸ Back Up Library…: a zip of the library files (as the app has them, saved or not) and
/// every original in storage, built entry by entry into the browser's memory (outside the wasm
/// heap) and downloaded. `names`: content hash → the photo's file name.
pub async fn backup(files: Files, backend: Backend, names: HashMap<String, String>) -> Result<(usize, f64), String> {
    let (blob, originals) = archive(files, &backend, &names, None).await?;
    let day: String = String::from(js_sys::Date::new_0().to_iso_string()).chars().take(10).collect();
    download_blob(&format!("{}-library-backup-{day}.zip", lcc_brand::BINARY), &blob)?;
    Ok((originals, blob.size()))
}

/// Use the same backup format for Files, with a bound on the total size and
/// precisely the originals referenced by the editable catalog.
pub async fn archive(
    files: Files,
    backend: &Backend,
    names: &HashMap<String, String>,
    files_limit: Option<f64>,
) -> Result<(web_sys::Blob, usize), String> {
    let parts = js_sys::Array::new();
    let mut zip = ZipWriter::default();
    let mut bytes = 0f64;
    let mut add = |zip: &mut ZipWriter, name: &str, data: &[u8]| -> Result<(), String> {
        let header = zip.entry(name, data)?;
        bytes += (header.len() + data.len()) as f64;
        check_archive_size(bytes, files_limit)?;
        parts.push(&Uint8Array::from(&header[..]));
        parts.push(&Uint8Array::from(data));
        Ok(())
    };
    add(&mut zip, "README.txt", lcc_brand::fill(README).as_bytes())?;
    for name in LIBRARY_FILES {
        if let Some(d) = files.get(name) {
            add(&mut zip, &format!("library/{name}"), &d)?;
        }
    }
    let mut originals = 0;
    let mut hashes = match files_limit {
        Some(_) => names.keys().cloned().collect(),
        None => backend.list("originals").await?,
    };
    hashes.sort_unstable();
    for hash in hashes {
        if !valid_hash(&hash) {
            continue;
        }
        let name = names.get(&hash).map_or("original", String::as_str);
        match backend.read(&storage_key(&hash)).await {
            Ok(Some(data)) => {
                if files_limit.is_some() && crate::store::content_hash(&data) != hash {
                    return Err(format!("the original for {name} is damaged"));
                }
                add(&mut zip, &original_entry(&hash, name), &data)?;
                originals += 1;
            }
            Ok(None) if files_limit.is_some() => return Err(format!("the original for {name} is missing")),
            Ok(None) => {}
            Err(e) => return Err(format!("reading an original from browser storage: {e}")),
        }
    }
    let tail = zip.finish()?;
    check_archive_size(bytes + tail.len() as f64, files_limit)?;
    parts.push(&Uint8Array::from(&tail[..]));
    let opts = web_sys::BlobPropertyBag::new();
    opts.set_type("application/zip");
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &opts).map_err(|e| format!("{e:?}"))?;
    Ok((blob, originals))
}

fn check_archive_size(bytes: f64, limit: Option<f64>) -> Result<(), String> {
    if limit.is_some_and(|limit| bytes > limit) {
        return Err("This catalog and its originals exceed the Files size limit.".into());
    }
    Ok(())
}

/// Bytes `start..end` of a picked file.
async fn read_range(file: &web_sys::Blob, start: u64, end: u64) -> Result<Vec<u8>, String> {
    let blob = file.slice_with_f64_and_f64(start as f64, end as f64).map_err(|e| format!("{e:?}"))?;
    let buf = JsFuture::from(blob.array_buffer()).await.map_err(|e| format!("{e:?}"))?;
    Ok(Uint8Array::new(&buf).to_vec())
}

/// Restore a backup into a new library folder (nothing in storage is deleted or overwritten),
/// then point [`ACTIVE_LIBRARY`] at it. Returns the folder's name; the caller reloads the page.
pub async fn restore(file: web_sys::File, backend: Backend) -> Result<String, String> {
    let dir = stage_restore(&file, &backend, false).await?;
    backend.write(ACTIVE_LIBRARY, dir.as_bytes()).await?;
    Ok(dir)
}

/// Validate and store a new catalog. The caller switches the active pointer
/// after checking that the editor may leave the current catalog.
pub async fn stage_restore(file: &web_sys::Blob, backend: &Backend, portable: bool) -> Result<String, String> {
    let len = file.size() as u64;
    let tail = read_range(file, len - tail_len(len), len).await?;
    let (cd_offset, cd_size) = find_central(&tail)?;
    let cd = read_range(file, cd_offset, cd_offset + cd_size).await?;
    let entries = parse_central(&cd)?;
    if !entries.iter().any(|e| e.name == "library/catalog.snap" || e.name == "library/catalog.log") {
        return Err(format!("this isn't a {} library backup (no library/catalog files)", lcc_brand::DISPLAY_NAME));
    }
    let dir = restored_dir_name(js_sys::Date::now());
    let result = write_restore(file, backend, &entries, &dir, portable).await;
    if result.is_err() {
        discard_restore(backend, &dir).await;
    }
    result.map(|()| dir)
}

pub async fn discard_restore(backend: &Backend, dir: &str) {
    for name in LIBRARY_FILES {
        if let Err(e) = backend.remove(&format!("{dir}/{name}")).await {
            log::warn!("couldn't discard an unused catalog file: {e}");
        }
    }
}

async fn write_restore(
    file: &web_sys::Blob,
    backend: &Backend,
    entries: &[crate::backup::ZipEntry],
    dir: &str,
    portable: bool,
) -> Result<(), String> {
    let files = Files::default();
    let mut originals = std::collections::HashSet::new();
    let mut written = 0usize;
    for (key, e) in restore_plan(entries, dir, file.size() as u64)? {
        // originals are named by their content: one already stored is the same file
        if !portable && key.starts_with("originals/") && backend.exists(&key).await? {
            continue;
        }
        let local = read_range(file, e.header, e.header + 30).await?;
        let start = data_offset(e, &local)?;
        let data = read_range(file, start, start + e.size).await?;
        verify(e, &data)?;
        let hash = key.strip_prefix("originals/");
        if let Some(hash) = hash {
            verify_original(e, hash, &data)?;
            if portable {
                originals.insert(hash.to_owned());
            }
        }
        backend.write(&key, &data).await.map_err(|err| format!("storing {}: {err}", e.name))?;
        if portable
            && let Some((_, name)) = key.split_once('/')
            && hash.is_none()
        {
            files.preload(name, data);
        }
        written += 1;
    }
    if portable {
        validate_catalog(files, &originals)?;
    }
    log::info!("app: restored {written} files into {dir}");
    Ok(())
}

fn validate_catalog(files: Files, originals: &std::collections::HashSet<String>) -> Result<(), String> {
    let (_, catalog, report) = lcc_engine::catalog::journal::Journal::open(Box::new(files.store())).map_err(|e| e.to_string())?;
    if report.created || report.failed != 0 || report.damaged.is_some() || !report.repaired.is_empty() {
        return Err("The backup does not contain a complete, readable catalog.".into());
    }
    for photo in catalog.photos() {
        if let lcc_engine::catalog::Source::File { path } = &photo.source
            && !crate::store::hash_of_path(path).is_some_and(|hash| originals.contains(hash))
        {
            return Err(format!("The backup is missing the original for {}.", photo.file_name));
        }
    }
    Ok(())
}

/// File ▸ Restore Library from Backup…: confirm, pick the zip, restore, reload.
pub fn pick_and_restore(backend: Backend, before_reload: impl FnOnce() + 'static) {
    let ok = confirm(&lcc_brand::fill(
        "Restore a {app} library backup?\n\nThe backup becomes the library in this browser and the page reloads. \
         The current library is not deleted: it stays in browser storage.",
    ));
    if !ok {
        return;
    }
    let Some(doc) = document() else { return };
    let Ok(input) = doc.create_element("input").map(|e| e.unchecked_into::<web_sys::HtmlInputElement>()) else { return };
    input.set_type("file");
    input.set_accept(".zip,application/zip");
    let inp = input.clone();
    let mut before_reload = Some(before_reload);
    let on_change = Closure::<dyn FnMut()>::new(move || {
        let Some(file) = inp.files().and_then(|f| f.get(0)) else { return };
        let backend = backend.clone();
        let before = before_reload.take();
        notice(format!("Restoring {}…", file.name()));
        wasm_bindgen_futures::spawn_local(async move {
            match restore(file, backend).await {
                Ok(_) => {
                    if let Some(f) = before {
                        f();
                    }
                    if let Some(w) = web_sys::window() {
                        let _ = w.location().reload();
                    }
                }
                Err(e) => notice(format!("Restore failed: {e}. Nothing was changed: the current catalog is still in use.")),
            }
        });
    });
    input.set_onchange(Some(on_change.as_ref().unchecked_ref()));
    on_change.forget();
    input.click();
}
