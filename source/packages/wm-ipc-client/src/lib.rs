#![allow(clippy::missing_errors_doc)]
#[cfg(windows)]
mod identity;
#[cfg(windows)]
pub mod native;
pub mod protocol;
#[cfg(windows)]
pub use identity::PeerProcess;

#[cfg(windows)]
mod client {
  use super::{native::Endpoint, protocol::*, PeerProcess};
  use anyhow::{ensure, Context, Result};
  use std::sync::Arc;
  use tokio::net::windows::named_pipe::NamedPipeClient;
  use uuid::Uuid;
  use wm_common::{
    ClientResponseData, ClientResponseMessage, EventSubscriptionMessage,
    WatchEvent, WmEvent,
  };

  pub struct IpcClient {
    stream: Option<NamedPipeClient>,
    peer: Arc<PeerProcess>,
    id: u64,
    subscription: Option<Uuid>,
  }
  impl IpcClient {
    pub async fn connect() -> Result<Self> {
      Self::connect_to(&Endpoint::installed()?).await
    }
    pub async fn connect_to(endpoint: &Endpoint) -> Result<Self> {
      let (stream, peer) = endpoint.connect().await?;
      Ok(Self {
        stream: Some(stream),
        peer,
        id: 0,
        subscription: None,
      })
    }
    pub fn peer(&self) -> Arc<PeerProcess> {
      self.peer.clone()
    }
    pub async fn request(
      &mut self,
      argv: &[String],
    ) -> Result<ClientResponseMessage> {
      ensure!(
        self.subscription.is_none(),
        "Use a separate connection for requests while subscribed"
      );
      self.id = self.id.checked_add(1).context("Request ID exhausted")?;
      let frame = encode(self.id, &argv, REQUEST_LIMIT)?;
      // A cancelled or failed request closes its stream; its outcome may be unknown.
      let mut stream =
        self.stream.take().context("IPC connection closed")?;
      let (id, bytes) = tokio::time::timeout(DEADLINE, async {
        write_frame(&mut stream, &frame).await?;
        read_frame(&mut stream, RESPONSE_LIMIT).await
      })
      .await
      .context("IPC response timed out; operation outcome unknown")??;
      ensure!(id == self.id, "Mismatched IPC response");
      let response: ClientResponseMessage =
        serde_json::from_slice(&bytes)?;
      self.subscription = match &response.data {
        Some(ClientResponseData::EventSubscribe(data)) => {
          Some(data.subscription_id)
        }
        Some(ClientResponseData::WatchSnapshot(data)) => {
          Some(data.subscription_id)
        }
        _ => None,
      };
      self.stream = Some(stream);
      Ok(response)
    }
    pub async fn next_event(
      &mut self,
    ) -> Result<EventSubscriptionMessage> {
      let subscription_id = self.subscription.context("Not subscribed")?;
      let event = self
        .receive_event(|e: &WmEvent| {
          matches!(e, WmEvent::ApplicationExiting)
        })
        .await?;
      Ok(EventSubscriptionMessage {
        subscription_id,
        data: Some(event),
        success: true,
        error: None,
      })
    }
    pub async fn next_watch_event(&mut self) -> Result<WatchEvent> {
      ensure!(self.subscription.is_some(), "Not subscribed");
      self
        .receive_event(|e: &WatchEvent| {
          matches!(e, WatchEvent::ApplicationExiting)
        })
        .await
    }
    async fn receive_event<T: serde::de::DeserializeOwned>(
      &mut self,
      exits: impl FnOnce(&T) -> bool,
    ) -> Result<T> {
      let mut stream =
        self.stream.take().context("IPC connection closed")?;
      let (id, bytes) = read_frame(&mut stream, RESPONSE_LIMIT).await?;
      ensure!(id == 0, "Unexpected response while subscribed");
      let event: T = serde_json::from_slice(&bytes)?;
      if exits(&event) {
        // Receipt, not kernel buffering, confirms graceful delivery.
        let _ =
          write_frame(&mut stream, &encode(0, &true, REQUEST_LIMIT)?)
            .await;
      } else {
        self.stream = Some(stream);
      }
      Ok(event)
    }
  }
}
#[cfg(windows)]
pub use client::*;
