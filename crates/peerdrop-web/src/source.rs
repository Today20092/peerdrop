//! Files that the person chose in the page, as items to send.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use bytes::Bytes;
use n0_future::Stream;
use peerdrop::path::distinct;
use peerdrop::wire::{Item, ItemKind};
use peerdrop::{Outgoing, Source, SourceReader};
use send_wrapper::SendWrapper;
use tokio::io::{AsyncRead, ReadBuf};
use wasm_bindgen::prelude::*;
use wasm_streams::readable::{IntoStream, ReadableStream, sys};

#[wasm_bindgen]
extern "C" {
    type Chosen;
    #[wasm_bindgen(method, getter)]
    fn path(this: &Chosen) -> String;
    #[wasm_bindgen(method, getter)]
    fn file(this: &Chosen) -> File;
    #[wasm_bindgen(method, getter, js_name = modified)]
    fn original_date(this: &Chosen) -> Option<f64>;

    type File;
    #[wasm_bindgen(method, getter)]
    fn size(this: &File) -> f64;
    #[wasm_bindgen(method, getter, js_name = type)]
    fn mime(this: &File) -> String;
    #[wasm_bindgen(method, getter, js_name = lastModified)]
    fn modified(this: &File) -> f64;
    #[wasm_bindgen(method, catch)]
    fn stream(this: &File) -> Result<sys::ReadableStream, JsValue>;
}

/// An item for each `{path, file}`. A browser hides the folder of a file, so two
/// can have one name: the later ones get a number (v2 §6.3).
pub fn outgoing(files: Vec<JsValue>) -> Result<Vec<Outgoing>, JsError> {
    let files: Vec<Chosen> = files.into_iter().map(JsCast::unchecked_into).collect();
    let paths: Vec<_> = files.iter().map(Chosen::path).collect();
    let raw: Vec<_> = paths.iter().map(String::as_str).collect();
    let named = files.iter().zip(distinct(&raw, &paths));
    named.map(|(chosen, path)| item(chosen, path)).collect()
}

/// Its id comes from its path, so a retry gives the same one.
fn item(chosen: &Chosen, path: String) -> Result<Outgoing, JsError> {
    let file = chosen.file();
    if path.is_empty() {
        return Err(JsError::new("a file without a name"));
    }
    let mime = Some(file.mime()).filter(|mime| !mime.is_empty());
    let modified = chosen.original_date().unwrap_or_else(|| file.modified());
    let item = Item {
        id: blake3::hash(path.as_bytes()).to_hex()[..16].to_owned(),
        kind: ItemKind::File,
        path: Some(path),
        size: Some(file.size() as u64),
        mime,
        modified_ms: ((0.0..=peerdrop::wire::MAX_INTEGER as f64).contains(&modified)
            && modified.fract() == 0.0)
            .then_some(modified as u64),
        ..Item::default()
    };
    let file = Arc::new(SendWrapper::new(file));
    let source = Source::new(move || {
        // Firefox clips slices at the original size, hiding growth from the sender's EOF check.
        let reader = file.stream().map_err(unreadable).map(|stream| {
            let pieces = Pieces {
                chunks: ReadableStream::from_raw(stream).into_stream(),
                ready: Bytes::new(),
            };
            Box::pin(Reading(SendWrapper::new(pieces))) as SourceReader
        });
        Box::pin(async { reader })
    });
    Ok(Outgoing {
        item,
        source: Some(source),
    })
}

fn unreadable(error: JsValue) -> std::io::Error {
    std::io::Error::other(format!("{error:?}"))
}

/// Holds at most one chunk from the browser.
struct Pieces {
    chunks: IntoStream<'static>,
    ready: Bytes,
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
        while this.ready.is_empty() {
            let Some(chunk) = ready!(Pin::new(&mut this.chunks).poll_next(cx)) else {
                return Poll::Ready(Ok(()));
            };
            let bytes: js_sys::Uint8Array = chunk.map_err(unreadable)?.unchecked_into();
            this.ready = bytes.to_vec().into();
        }
        let len = buf.remaining().min(this.ready.len());
        buf.put_slice(&this.ready.split_to(len));
        Poll::Ready(Ok(()))
    }
}
