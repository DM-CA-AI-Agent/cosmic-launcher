// SPDX-License-Identifier: GPL-3.0-only

//! Runs the pop-launcher service and relays requests and responses.

use futures::StreamExt;
use pop_launcher_service::{Args, IpcClient};
use tokio::sync::mpsc;

/// Starts a pop-launcher client on the current tokio runtime. It is launched on
/// the first request, and again after it exits.
pub fn start() -> (
    mpsc::UnboundedSender<pop_launcher::Request>,
    mpsc::UnboundedReceiver<pop_launcher::Response>,
) {
    let (request_tx, mut requests) = mpsc::unbounded_channel::<pop_launcher::Request>();
    let (response_tx, response_rx) = mpsc::unbounded_channel();

    tokio::spawn(async move {
        let mut client: Option<IpcClient> = None;
        let (closed_tx, mut closed) = mpsc::unbounded_channel::<()>();
        loop {
            tokio::select! {
                Some(()) = closed.recv() => client = None,
                request = requests.recv() => {
                    let Some(request) = request else { break };
                    if client.is_none() {
                        client = connect(response_tx.clone(), closed_tx.clone());
                    }
                    if let Some(client) = &mut client
                        && let Err(error) = client.send(request).await
                    {
                        tracing::error!(%error, "could not send to pop-launcher");
                    }
                }
            }
        }
    });

    (request_tx, response_rx)
}

fn connect(
    responses: mpsc::UnboundedSender<pop_launcher::Response>,
    closed: mpsc::UnboundedSender<()>,
) -> Option<IpcClient> {
    let args = Args {
        max_files: 20,
        max_open: 99,
        max_search: 20,
    };
    match IpcClient::new_with_args(args) {
        Ok((client, incoming)) => {
            tokio::spawn(async move {
                let mut incoming = std::pin::pin!(incoming);
                while let Some(response) = incoming.next().await {
                    if responses.send(response).is_err() {
                        break;
                    }
                }
                closed.send(()).ok();
            });
            Some(client)
        }
        Err(error) => {
            tracing::error!(%error, "pop-launcher failed to start");
            None
        }
    }
}
