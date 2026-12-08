//! Watch the existing recovery child without a periodic health poll.
use std::time::Duration;

use anyhow::Context;
use tokio::{
  process::{Child, Command},
  time::Instant,
};
use wm_ipc_client::PeerProcess;

const MAX_RETRIES: u8 = 5;
const HEALTHY_FOR: Duration = Duration::from_secs(60);

#[derive(Default)]
struct RestartBudget {
  retries: u8,
}

impl RestartBudget {
  fn next_delay(&mut self, healthy: bool) -> Option<Duration> {
    if healthy {
      self.retries = 0;
    }
    if self.retries >= MAX_RETRIES {
      return None;
    }
    let delay = Duration::from_millis(250 * (1u64 << self.retries));
    self.retries += 1;
    Some(delay)
  }
}

pub(crate) struct WatcherSupervisor {
  child: Option<Child>,
  started: Option<Instant>,
  retry_at: Option<Instant>,
  budget: RestartBudget,
  parent_created: Option<u64>,
}

impl WatcherSupervisor {
  pub(crate) fn new() -> Self {
    let parent_created = match PeerProcess::current_creation_time() {
      Ok(created) => Some(created),
      Err(err) => {
        tracing::error!("Cannot identify WM for Watcher: {err}");
        None
      }
    };
    let mut supervisor = Self {
      child: None,
      started: None,
      retry_at: None,
      budget: RestartBudget::default(),
      parent_created,
    };
    if parent_created.is_some() {
      supervisor.start();
    }
    supervisor
  }

  fn spawn(&self) -> anyhow::Result<Child> {
    let path = std::env::current_exe()?
      .parent()
      .context("Cannot resolve Watcher directory")?
      .join("glazewm-watcher.exe");
    let created = self.parent_created.context("Missing WM identity")?;
    // The Watcher must survive WM termination to perform crash cleanup.
    Command::new(path)
      .arg(std::process::id().to_string())
      .arg(created.to_string())
      .kill_on_drop(false)
      .spawn()
      .context("Failed to launch Watcher")
  }

  fn schedule_retry(&mut self, healthy: bool) {
    self.retry_at = self
      .budget
      .next_delay(healthy)
      .map(|delay| Instant::now() + delay);
    if self.retry_at.is_none() {
      tracing::error!(
        "Watcher restart budget exhausted; crash protection degraded"
      );
    }
  }

  fn start(&mut self) {
    self.retry_at = None;
    match self.spawn() {
      Ok(child) => {
        self.child = Some(child);
        self.started = Some(Instant::now());
      }
      Err(err) => {
        tracing::warn!("Watcher launch failed: {err}");
        self.schedule_retry(false);
      }
    }
  }

  /// Cancellation-safe wait on the child process, or one scheduled retry.
  /// No timer is active while a child is alive. Never start a second child
  /// if waiting failed and we cannot establish that the first one exited.
  pub(crate) async fn next_event(&mut self) {
    if let Some(child) = self.child.as_mut() {
      let outcome = child.wait().await;
      self.child = None;
      let healthy = self
        .started
        .take()
        .is_some_and(|t| t.elapsed() >= HEALTHY_FOR);
      match outcome {
        Ok(status) => {
          tracing::warn!("Watcher exited while WM was active: {status}");
          self.schedule_retry(healthy);
        }
        Err(err) => {
          tracing::error!(
            "Watcher wait failed; refusing duplicate child: {err}"
          );
        }
      }
    } else if let Some(at) = self.retry_at {
      tokio::time::sleep_until(at).await;
      self.start();
    } else {
      std::future::pending::<()>().await;
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn phase1c_restart_budget_is_bounded_and_recovers_after_healthy_child() {
    let mut budget = RestartBudget::default();
    for millis in [250, 500, 1000, 2000, 4000] {
      assert_eq!(
        budget.next_delay(false),
        Some(Duration::from_millis(millis))
      );
    }
    assert_eq!(budget.next_delay(false), None);
    assert_eq!(budget.next_delay(true), Some(Duration::from_millis(250)));
  }
}
