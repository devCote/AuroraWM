use windows::{
  core::{w, PCWSTR},
  Win32::{
    Foundation::{
      CloseHandle, GetLastError, ERROR_ALREADY_EXISTS,
      ERROR_FILE_NOT_FOUND, HANDLE,
    },
    System::Threading::{
      CreateMutexW, OpenMutexW, SYNCHRONIZATION_ACCESS_RIGHTS,
    },
  },
};

/// Arbitrary GUID to uniquely identify the application.
const APP_GUID: PCWSTR = w!("Local\\325d0ed7-7f60-4925-8d1b-aa287b26b218");

/// Platform-specific implementation of [`SingleInstance`].
pub struct SingleInstance {
  handle: HANDLE,
}

impl SingleInstance {
  /// Implements [`SingleInstance::new`].
  pub(crate) fn new() -> crate::Result<Self> {
    Self::new_named(APP_GUID)
  }

  fn new_named(name: PCWSTR) -> crate::Result<Self> {
    // Use the existence of the session-local kernel object, not ownership
    // (ownership is thread-affine, while the application guard can move).
    let handle = unsafe { CreateMutexW(None, false, name) }?;

    if let Err(err) = unsafe { GetLastError() } {
      if err == ERROR_ALREADY_EXISTS.into() {
        let _ = unsafe { CloseHandle(handle) };
        return Err(crate::Error::Platform(
          "Another instance of the application is already running."
            .to_string(),
        ));
      }
    }

    Ok(Self { handle })
  }

  /// Implements [`SingleInstance::is_running`].
  #[must_use]
  pub(crate) fn is_running() -> bool {
    Self::is_running_named(APP_GUID)
  }

  fn is_running_named(name: PCWSTR) -> bool {
    let res = unsafe {
      OpenMutexW(SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000), false, name)
    };

    // If the mutex exists, then another instance is running.
    match res {
      Ok(handle) => {
        let _ = unsafe { CloseHandle(handle) };
        true
      }
      // Access denied and other unexpected errors are not proof of
      // absence.
      Err(err) => err != ERROR_FILE_NOT_FOUND.into(),
    }
  }
}

impl Drop for SingleInstance {
  fn drop(&mut self) {
    unsafe {
      let _ = CloseHandle(self.handle);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn phase1c_single_instance_probe_does_not_hold_kernel_object_alive() {
    // Never use the production mutex in a test.
    let name: Vec<u16> =
      format!("Local\\Aurora.Test.Instance.{}", std::process::id())
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let name = PCWSTR(name.as_ptr());
    assert!(!SingleInstance::is_running_named(name));
    let instance = SingleInstance::new_named(name).unwrap();
    assert!(SingleInstance::is_running_named(name));
    assert!(SingleInstance::new_named(name).is_err());
    drop(instance);
    assert!(!SingleInstance::is_running_named(name));
  }
}
