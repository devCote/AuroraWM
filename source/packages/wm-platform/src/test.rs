#![feature(iterator_try_collect)]

#[macro_use]
extern crate libtest_mimic_collect;

mod dispatcher;
mod display;
mod error;
mod event_loop;
mod keybinding_listener;
mod models;
mod mouse_listener;
mod native_window;
mod platform_event;
mod platform_impl;
mod thread_bound;
mod window_listener;
mod window_recovery;

pub use dispatcher::*;
pub use display::*;
pub use error::*;
pub use event_loop::*;
pub use keybinding_listener::*;
pub use models::*;
pub use mouse_listener::*;
pub use native_window::*;
pub use platform_event::*;
pub use thread_bound::*;
pub use window_listener::*;
pub use window_recovery::*;

#[cfg(target_os = "windows")]
fn supervise_test_process() {
  use std::{env, os::windows::io::AsRawHandle, process};

  use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::WaitForSingleObject,
  };

  const CHILD: &str = "GLAZEWM_PLATFORM_TEST_CHILD";
  if env::var_os(CHILD).is_some() {
    return;
  }
  let mut child = process::Command::new(env::current_exe().unwrap())
    .args(env::args_os().skip(1))
    .env(CHILD, "1")
    .spawn()
    .expect("start isolated wm-platform test process");
  // The parent owns this child handle until after the native wait.
  let handle = HANDLE(child.as_raw_handle() as isize);
  let wait = unsafe { WaitForSingleObject(handle, 60_000) };
  if wait == WAIT_OBJECT_0 {
    process::exit(child.wait().unwrap().code().unwrap_or(1));
  }
  let _ = child.kill();
  let _ = child.wait();
  if wait == WAIT_TIMEOUT {
    eprintln!("wm-platform test process exceeded 60 seconds");
  } else {
    eprintln!("Failed to wait for wm-platform test process: {wait:?}");
  }
  process::exit(1);
}

pub fn main() {
  #[cfg(target_os = "windows")]
  supervise_test_process();
  // Due to macOS requiring the main thread for some UI APIs, these
  // tests must execute on the main thread. Until this is natively
  // supported via cargo's test harness, we use `libtest_mimic_collect`.
  //
  // To run these tests, run `cargo test <...args> -- --test-threads=1`.
  //
  // Ref: https://github.com/rust-lang/rust/issues/104053
  libtest_mimic_collect::TestCollection::run();
}
