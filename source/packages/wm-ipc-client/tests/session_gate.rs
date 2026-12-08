//! Run this same fixture binary under two real tokens in a disposable Windows VM.
#![cfg(windows)]
use anyhow::{ensure, Result};
use std::{sync::Arc, time::Duration};
use wm_ipc_client::native::{Endpoint, Listener};

#[tokio::test]
#[ignore = "two-process Windows identity gate; see A03_SECURITY_VALIDATION.md"]
async fn a03_vm_session_gate() -> Result<()> {
  let id = std::env::var("AURORA_QA_PAIR")?.parse()?;
  let ep = Arc::new(Endpoint::isolated_pair(id)?);
  match std::env::var("AURORA_QA_ROLE")?.as_str() {
    "host" => {
      let mut slots = Listener::bind(ep.clone())?;
      let (mut listener, mut pipe) = slots.remove(1);
      drop(slots);
      println!("QA_READY {id}");
      tokio::time::timeout(Duration::from_secs(90), async {
        let peer = loop {
          let connected = pipe.connect().await;
          listener.occupied();
          if connected.is_ok() {
            if let Ok((_role, peer)) = ep.admit(&mut pipe).await {
              break peer;
            }
          } else if !matches!(
            connected.err().and_then(|e| e.raw_os_error()),
            Some(109 | 232 | 233)
          ) {
            anyhow::bail!("Fixture listener failed");
          }
          let _ = pipe.disconnect();
          drop(pipe);
          pipe = listener.next_pipe()?;
        };
        ensure!(
          peer.pid != std::process::id(),
          "requires a separate process"
        );
        // Client confirms receipt before the server drops its last handle.
        let mut receipt = [0; 1];
        tokio::io::AsyncReadExt::read_exact(&mut pipe, &mut receipt)
          .await?;
        ensure!(receipt == [1], "missing receipt");
        Ok::<_, anyhow::Error>(())
      })
      .await??;
    }
    "allow" => {
      let (mut p, peer) = ep.connect().await?;
      ensure!(peer.pid != std::process::id(), "expected host");
      tokio::io::AsyncWriteExt::write_all(&mut p, &[1]).await?;
    }
    "deny" => {
      let result = ep.connect().await;
      let Err(error) = result else {
        anyhow::bail!("unexpected admission");
      };
      println!("QA_DENIED {error:#}");
    }
    _ => anyhow::bail!("Expected host, allow or deny"),
  }
  Ok(())
}
