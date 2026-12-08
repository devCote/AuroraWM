#![warn(clippy::all, clippy::pedantic)]
#![allow(clippy::missing_errors_doc)]

#[cfg(windows)]
pub async fn start(args: Vec<String>) -> anyhow::Result<()> {
  use wm_common::{ClientResponseData, WmEvent};
  let mut client = wm_ipc_client::IpcClient::connect().await?;
  let response = client.request(command_args(&args)?).await?;
  if matches!(response.data, Some(ClientResponseData::EventSubscribe(_))) {
    loop {
      let event = client.next_event().await?;
      println!("{}", serde_json::to_string(&event)?);
      if matches!(event.data, Some(WmEvent::ApplicationExiting)) {
        break;
      }
    }
  } else {
    println!("{}", serde_json::to_string(&response)?);
    anyhow::ensure!(response.success, "IPC request rejected");
  }
  Ok(())
}

#[cfg(not(windows))]
pub async fn start(_: Vec<String>) -> anyhow::Result<()> {
  anyhow::bail!("Secure Aurora IPC requires Windows")
}

#[cfg(windows)]
fn command_args(args: &[String]) -> anyhow::Result<&[String]> {
  anyhow::ensure!(args.len() > 1, "Missing IPC command");
  Ok(&args[1..])
}

#[cfg(all(test, windows))]
mod tests {
  #[test]
  fn a03_cli_preserves_argument_boundaries() {
    let args =
      ["cli", "command", "focus", "--workspace", "Тест с пробелом"]
        .map(String::from);
    assert_eq!(super::command_args(&args).unwrap(), &args[1..]);
    assert!(super::command_args(&args[..1]).is_err());
  }
}
