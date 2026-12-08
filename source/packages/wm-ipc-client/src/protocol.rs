use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{
  io::{self, Write},
  time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;
use wm_common::IPC_VERSION;

pub const REQUEST_LIMIT: usize = 16 * 1024;
pub const RESPONSE_LIMIT: usize = 1024 * 1024;
pub const DEADLINE: Duration = Duration::from_secs(5);
pub const HELLO_SIZE: usize = 22;

pub fn hello() -> [u8; HELLO_SIZE] {
  let mut bytes = [0; HELLO_SIZE];
  bytes[..4].copy_from_slice(b"GWIP");
  bytes[4..6].copy_from_slice(&IPC_VERSION.to_le_bytes());
  bytes[6..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
  bytes
}

pub fn check_hello(bytes: &[u8; HELLO_SIZE]) -> Result<()> {
  ensure!(
    &bytes[..4] == b"GWIP" && bytes[4..6] == IPC_VERSION.to_le_bytes(),
    "Unsupported IPC protocol"
  );
  Ok(())
}

struct Capped {
  bytes: Vec<u8>,
  limit: usize,
}
impl Write for Capped {
  fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
    if buf.len() > self.limit - self.bytes.len() {
      return Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "IPC frame too large",
      ));
    }
    self.bytes.extend_from_slice(buf);
    Ok(buf.len())
  }
  fn flush(&mut self) -> io::Result<()> {
    Ok(())
  }
}

pub fn encode(
  id: u64,
  value: &impl Serialize,
  limit: usize,
) -> Result<Vec<u8>> {
  let mut out = Capped {
    bytes: vec![0; 12],
    limit: limit + 12,
  };
  serde_json::to_writer(&mut out, value)?;
  let size = u32::try_from(out.bytes.len() - 12)?;
  out.bytes[..4].copy_from_slice(&size.to_le_bytes());
  out.bytes[4..12].copy_from_slice(&id.to_le_bytes());
  Ok(out.bytes)
}

pub async fn read_frame(
  reader: &mut (impl AsyncRead + Unpin),
  limit: usize,
) -> Result<(u64, Vec<u8>)> {
  // Idle established connections need no timer. Once a frame starts,
  // its *entire* header and payload share one deadline.
  let mut header = [0; 12];
  reader.read_exact(&mut header[..1]).await?;
  timeout(DEADLINE, async {
    reader.read_exact(&mut header[1..]).await?;
    let size = u32::from_le_bytes(header[..4].try_into()?) as usize;
    ensure!((1..=limit).contains(&size), "Invalid IPC frame size");
    let id = u64::from_le_bytes(header[4..].try_into()?);
    let mut bytes = vec![0; size];
    reader.read_exact(&mut bytes).await?;
    Ok((id, bytes))
  })
  .await
  .context("IPC frame timed out")?
}

pub async fn write_frame(
  writer: &mut (impl AsyncWrite + Unpin),
  bytes: &[u8],
) -> Result<()> {
  timeout(DEADLINE, async {
    writer.write_all(bytes).await?;
    writer.flush().await
  })
  .await
  .context("IPC write timed out")??;
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn a03_version_and_encoding_bounds() {
    let mut h = hello();
    assert!(check_hello(&h).is_ok());
    h[4] = 255;
    assert!(check_hello(&h).is_err());
    assert!(encode(1, &"abcdefgh", 4).is_err());
  }
  #[tokio::test]
  async fn a03_fragmented_frame_and_eof() -> Result<()> {
    let (mut a, mut b) = tokio::io::duplex(1);
    let frame = encode(42, &["a b", "Ω"], 64)?;
    let send = async { write_frame(&mut a, &frame).await };
    let (_, (id, data)) = tokio::try_join!(send, read_frame(&mut b, 64))?;
    assert_eq!(id, 42);
    assert_eq!(
      serde_json::from_slice::<Vec<String>>(&data)?,
      ["a b", "Ω"]
    );
    drop(a);
    assert!(read_frame(&mut b, 64).await.is_err());
    Ok(())
  }
  #[tokio::test]
  async fn a03_reject_length_before_body_and_partial_eof() {
    let mut h = [0; 12];
    h[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(read_frame(&mut h.as_slice(), REQUEST_LIMIT).await.is_err());
    assert!(read_frame(&mut h[..3].as_ref(), REQUEST_LIMIT)
      .await
      .is_err());
  }
}
