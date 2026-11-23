//! Browser catalog backup and restore through the same-origin Files host.

use std::cell::{Cell, OnceCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use lcc_engine::catalog::Source;
use serde_json::json;
use wasm_bindgen::prelude::*;

use super::WebApp;
use crate::backend::Backend;
use crate::files::Files;
use crate::safety;
use crate::store::{content_hash, hash_of_path, original_path, storage_key};

const MAX_BYTES: usize = 128 << 20;
pub(super) type Requests = Rc<Cell<Option<&'static str>>>;

pub(super) struct State {
    pub(super) requests: Requests,
    saved: u64,
}

impl State {
    pub(super) fn new(files: &Files) -> Self {
        Self { requests: Requests::default(), saved: files.archive_revision() }
    }
}

thread_local! {
    static RUNNER: OnceCell<eframe::WebRunner> = const { OnceCell::new() };
}

pub(super) fn register(runner: eframe::WebRunner) {
    RUNNER.with(|slot| {
        let _ = slot.set(runner);
    });
}

fn js_error(message: &str) -> JsValue {
    js_sys::Error::new(message).into()
}

fn with_editor<T>(f: impl FnOnce(&mut WebApp) -> Result<T, String>) -> Result<T, JsValue> {
    RUNNER
        .with(|slot| {
            let mut app = slot.get()?.app_mut::<WebApp>()?;
            Some(f(&mut app))
        })
        .ok_or_else(|| js_error("The catalog editor is starting."))?
        .map_err(|message| js_error(&message))
}

fn backend(app: &WebApp) -> Result<Backend, String> {
    if app.frozen.get() {
        return Err("The catalog is unavailable for editing.".into());
    }
    app.backend.clone().ok_or_else(|| "The browser could not open the Files workspace storage.".into())
}

fn revision(app: &WebApp) -> String {
    format!("{}:{}", app.lib_dir, app.files.archive_revision())
}

fn settle_edits(app: &mut WebApp) -> Result<(), String> {
    app.app.session.end_interaction().map_err(|e| e.to_string())?;
    app.app.session.persist().map_err(|e| e.to_string())?;
    if let Some(refusal) = crate::backup::unsaved_refusal(app.app.session.unsaved()) {
        return Err(refusal);
    }
    Ok(())
}

fn originals(app: &WebApp) -> Result<HashMap<String, String>, String> {
    let mut names = HashMap::new();
    for photo in app.app.session.catalog.photos() {
        if let Source::File { path } = &photo.source {
            let hash = hash_of_path(path)
                .filter(|hash| crate::backup::valid_hash(hash))
                .ok_or_else(|| format!("The original for {} is outside browser storage.", photo.file_name))?;
            names.insert(hash.to_owned(), photo.file_name.clone());
        }
    }
    Ok(names)
}

#[wasm_bindgen]
pub fn workspace_ready() -> bool {
    RUNNER.with(|slot| slot.get().is_some())
}

#[wasm_bindgen]
pub fn project_identity() -> Result<String, JsValue> {
    with_editor(|app| {
        backend(app)?;
        Ok(app.lib_dir.clone())
    })
}

#[wasm_bindgen]
pub fn project_dirty() -> bool {
    with_editor(|app| {
        Ok(app.workspace.as_ref().is_some_and(|state| state.saved != app.files.archive_revision()) || app.app.session.unsaved().is_some())
    })
    .unwrap_or(false)
}

#[wasm_bindgen]
pub fn take_file_request() -> Option<String> {
    with_editor(|app| Ok(app.workspace.as_ref().and_then(|state| state.requests.take()).map(str::to_owned))).ok().flatten()
}

#[wasm_bindgen]
pub fn import_extensions() -> String {
    super::accept_list()
}

#[wasm_bindgen]
pub async fn import_photo(name: String, bytes: Vec<u8>) -> Result<bool, JsValue> {
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return Err(js_error("Choose a photo within the Files size limit."));
    }
    let (backend, identity) = with_editor(|app| Ok((backend(app)?, app.lib_dir.clone())))?;
    let hash = content_hash(&bytes);
    let path = original_path(&hash, &name);
    backend.write(&storage_key(&hash), &bytes).await.map_err(|e| js_error(&e))?;
    let added = with_editor(|app| {
        if app.lib_dir != identity || app.frozen.get() {
            return Err("The catalog changed before import completed.".into());
        }
        app.originals.insert(&hash, Arc::from(bytes));
        let report = app.app.run("library.import", json!({ "paths": [path] }))?;
        if let Some(error) = report.pointer("/failed/0/1").and_then(serde_json::Value::as_str) {
            return Err(error.to_owned());
        }
        Ok(["imported", "restored"].iter().any(|key| report.get(key).and_then(serde_json::Value::as_array).is_some_and(|a| !a.is_empty())))
    })?;
    super::request_repaint();
    Ok(added)
}

/// Take a portable backup of the current catalog and its original photos.
#[wasm_bindgen]
pub async fn project_snapshot() -> Result<JsValue, JsValue> {
    let (backend, files, originals, revision) = with_editor(|app| {
        let backend = backend(app)?;
        settle_edits(app)?;
        app.app.session.save_view();
        Ok((backend, app.files.clone(), originals(app)?, revision(app)))
    })?;
    let (blob, _) = safety::archive(files, &backend, &originals, Some(MAX_BYTES as f64)).await.map_err(|e| js_error(&e))?;
    let snapshot = js_sys::Object::new();
    js_sys::Reflect::set(&snapshot, &"blob".into(), &blob)?;
    js_sys::Reflect::set(&snapshot, &"revision".into(), &revision.into())?;
    Ok(snapshot.into())
}

#[wasm_bindgen]
pub fn project_saved(saved_revision: &str) -> Result<bool, JsValue> {
    with_editor(|app| {
        if revision(app) != saved_revision || app.app.session.unsaved().is_some() {
            return Ok(false);
        }
        let state = app.workspace.as_mut().ok_or("The Files workspace is unavailable.")?;
        state.saved = app.files.archive_revision();
        Ok(true)
    })
}

/// Prepare an editable catalog and switch the pointer after validation. The
/// host reloads the frame and binds Files only once this catalog opens.
#[wasm_bindgen]
pub async fn open_project(blob: web_sys::Blob) -> Result<String, JsValue> {
    if blob.size() <= 0.0 || blob.size() > MAX_BYTES as f64 {
        return Err(js_error("Choose a catalog within the Files size limit."));
    }
    let (backend, expected) = with_editor(|app| {
        let backend = backend(app)?;
        settle_edits(app)?;
        Ok((backend, revision(app)))
    })?;
    let dir = safety::stage_restore(&blob, &backend, true).await.map_err(|e| js_error(&e))?;
    let frozen = with_editor(|app| {
        settle_edits(app)?;
        if revision(app) != expected {
            return Err("The catalog changed while opening the backup. Open the backup again.".into());
        }
        app.frozen.set(true);
        Ok(app.frozen.clone())
    });
    let frozen = match frozen {
        Ok(frozen) => frozen,
        Err(e) => {
            safety::discard_restore(&backend, &dir).await;
            return Err(e);
        }
    };
    if let Err(e) = backend.write(crate::backup::ACTIVE_LIBRARY, dir.as_bytes()).await {
        frozen.set(false);
        safety::discard_restore(&backend, &dir).await;
        return Err(js_error(&e));
    }
    Ok(dir)
}
