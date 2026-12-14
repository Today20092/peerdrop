//! Files that the person chose in the page, as items to send.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use n0_future::boxed::BoxFuture;
use peerdrop::wire::{Item, ItemKind};
use peerdrop::{Outgoing, Source, SourceReader};
use send_wrapper::SendWrapper;
use tokio::io::{AsyncRead, ReadBuf};
use wasm_bindgen::prelude::*;

const CHUNK: f64 = 262_144.0;

#[wasm_bindgen]
extern "C" {
    type Chosen;
    #[wasm_bindgen(method, getter)]
    fn path(this: &Chosen) -> String;
    #[wasm_bindgen(method, getter)]
    fn file(this: &Chosen) -> File;

    #[derive(Clone)]
    type File;
    #[wasm_bindgen(method, getter)]
    fn size(this: &File) -> f64;
    #[wasm_bindgen(method, getter, js_name = type)]
    fn mime(this: &File) -> String;
    #[wasm_bindgen(method, getter, js_name = lastModified)]
    fn modified(this: &File) -> f64;
    #[wasm_bindgen(method)]
    fn slice(this: &File, from: f64, to: f64) -> File;
    #[wasm_bindgen(method, catch, js_name = arrayBuffer)]
    async fn bytes(this: &File) -> Result<JsValue, JsValue>;
}

/// An item for `{path, file}`. Its id comes from its path, so a retry gives the
/// same one.
pub fn outgoing(chosen: JsValue) -> Result<Outgoing, JsError> {
    let chosen: Chosen = chosen.unchecked_into();
    let (path, file) = (chosen.path(), chosen.file());
    if path.is_empty() {
        return Err(JsError::new("a file without a name"));
    }
    let mime = Some(file.mime()).filter(|mime| !mime.is_empty());
    let item = Item {
        id: blake3::hash(path.as_bytes()).to_hex()[..16].to_owned(),
        kind: ItemKind::File,
        path: Some(path),
        size: Some(file.size() as u64),
        mime,
        modified_ms: Some(file.modified() as u64),
        ..Item::default()
    };
    let file = Arc::new(SendWrapper::new(file));
    let source = Source::new(move || {
        let reader: SourceReader = Box::pin(Reading(SendWrapper::new(Pieces {
            file: (**file).clone(),
            at: 0.0,
            coming: None,
            ready: Vec::new(),
            given: 0,
        })));
        Box::pin(async { Ok(reader) })
    });
    Ok(Outgoing {
        item,
        source: Some(source),
    })
}

/// Reads a file in pieces, so that a large one is never in memory.
struct Pieces {
    file: File,
    at: f64,
    coming: Option<BoxFuture<Result<JsValue, JsValue>>>,
    ready: Vec<u8>,
    given: usize,
}

/// The engine asks for a reader that may go to another thread. A worker has one.
struct Reading(SendWrapper<Pieces>);

impl AsyncRead for Reading {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = &mut *self.0;
        if this.given == this.ready.len() {
            if this.at >= this.file.size() {
                return Poll::Ready(Ok(()));
            }
            let coming = this.coming.get_or_insert_with(|| {
                let piece = this.file.slice(this.at, this.at + CHUNK);
                Box::pin(async move { piece.bytes().await })
            });
            let read = ready!(coming.as_mut().poll(cx));
            this.coming = None;
            // The file changed or is gone.
            let read = read.map_err(|e| std::io::Error::other(format!("{e:?}")))?;
            this.ready = js_sys::Uint8Array::new(&read).to_vec();
            this.given = 0;
            this.at += this.ready.len() as f64;
        }
        let len = buf.remaining().min(this.ready.len() - this.given);
        buf.put_slice(&this.ready[this.given..this.given + len]);
        this.given += len;
        Poll::Ready(Ok(()))
    }
}
