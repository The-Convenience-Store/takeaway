use std::sync::Arc;

use desktop_runtime::{Result, ServiceError};
use futures::{
    SinkExt, StreamExt,
    channel::{mpsc, oneshot},
    future::BoxFuture,
};
use reqwest::Url;

type OpenUrl = (Url, oneshot::Sender<Result<()>>);

/// Opens browser pages for services that run off the main thread. Keep the receiver in the
/// application, not in a transient settings pane.
pub struct NativeHost {
    sender: mpsc::Sender<OpenUrl>,
}

impl NativeHost {
    pub fn install(cx: &mut gpui::App) -> Arc<Self> {
        let (sender, mut commands) = mpsc::channel::<OpenUrl>(8);
        cx.spawn(async move |cx| {
            while let Some((url, reply)) = commands.next().await {
                cx.update(|cx| cx.open_url(url.as_str()));
                let _ = reply.send(Ok(()));
            }
        })
        .detach();
        Arc::new(Self { sender })
    }

    pub fn open_url(&self, url: Url) -> BoxFuture<'static, Result<()>> {
        let mut sender = self.sender.clone();
        Box::pin(async move {
            let (reply, receive) = oneshot::channel();
            sender
                .send((url, reply))
                .await
                .map_err(|_| ServiceError::Closed)?;
            receive.await.map_err(|_| ServiceError::Closed)?
        })
    }
}
