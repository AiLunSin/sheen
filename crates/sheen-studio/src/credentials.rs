//! Windows Credential Manager storage for the LLM API key.
//!
//! The key never lives in a config file: only the target name is persisted.
//! This mirrors the reference desktop app's secure-store pattern.

const LLM_KEY_TARGET: &str = "sheen-studio/llm-api-key";

pub fn write(secret: &str) -> Result<(), String> {
    win::write(LLM_KEY_TARGET, secret.as_bytes())
}

pub fn read() -> Result<Option<String>, String> {
    win::read(LLM_KEY_TARGET)
        .map(|bytes| bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
}

pub fn delete() -> Result<(), String> {
    win::delete(LLM_KEY_TARGET)
}

#[cfg(windows)]
mod win {
    use core::ffi::c_void;

    use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    };

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(core::iter::once(0)).collect()
    }

    fn last_error() -> String {
        unsafe { GetLastError() }.to_string()
    }

    pub(super) fn write(target: &str, bytes: &[u8]) -> Result<(), String> {
        let target_wide = wide(target);
        let size = u32::try_from(bytes.len()).map_err(|_| "credential too large".to_owned())?;
        let mut credential: CREDENTIALW = unsafe { core::mem::zeroed() };
        credential.Type = CRED_TYPE_GENERIC;
        credential.TargetName = target_wide.as_ptr() as *mut u16;
        credential.CredentialBlobSize = size;
        credential.CredentialBlob = bytes.as_ptr() as *mut u8;
        credential.Persist = CRED_PERSIST_LOCAL_MACHINE;
        let ok = unsafe { CredWriteW(&credential, 0) };
        if ok == 0 {
            Err(format!("CredWriteW failed: {}", last_error()))
        } else {
            Ok(())
        }
    }

    pub(super) fn read(target: &str) -> Result<Option<Vec<u8>>, String> {
        let target_wide = wide(target);
        let mut ptr: *mut CREDENTIALW = core::ptr::null_mut();
        let ok = unsafe { CredReadW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
        if ok == 0 {
            return match unsafe { GetLastError() } {
                ERROR_NOT_FOUND => Ok(None),
                _ => Err(format!("CredReadW failed: {}", last_error())),
            };
        }
        if ptr.is_null() {
            return Ok(None);
        }
        let credential = unsafe { &*ptr };
        let bytes = if credential.CredentialBlobSize == 0 || credential.CredentialBlob.is_null() {
            Vec::new()
        } else {
            unsafe {
                core::slice::from_raw_parts(
                    credential.CredentialBlob as *const u8,
                    credential.CredentialBlobSize as usize,
                )
            }
            .to_vec()
        };
        unsafe { CredFree(ptr as *const c_void) };
        Ok(Some(bytes))
    }

    pub(super) fn delete(target: &str) -> Result<(), String> {
        let target_wide = wide(target);
        let ok = unsafe { CredDeleteW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            return match unsafe { GetLastError() } {
                ERROR_NOT_FOUND => Ok(()),
                _ => Err(format!("CredDeleteW failed: {}", last_error())),
            };
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod win {
    pub(super) fn write(_: &str, _: &[u8]) -> Result<(), String> {
        Err("unsupported".to_owned())
    }

    pub(super) fn read(_: &str) -> Result<Option<Vec<u8>>, String> {
        Err("unsupported".to_owned())
    }

    pub(super) fn delete(_: &str) -> Result<(), String> {
        Err("unsupported".to_owned())
    }
}
