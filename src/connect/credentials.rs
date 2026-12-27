//! Keeps tokens and keys in Windows Credential Manager, encrypted for this Windows user.

use anyhow::{Context, Result};
use windows::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME};
use windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};
use windows::core::{HSTRING, PWSTR};

pub const NOTION: &str = "LectureNexus/Notion";
pub const NVIDIA: &str = "LectureNexus/NVIDIA";

pub fn write(name: &str, secret: &str) -> Result<()> {
    let target = HSTRING::from(name);
    let mut blob = secret.as_bytes().to_vec();
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_ptr().cast_mut()),
        LastWritten: FILETIME::default(),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: Windows copies the data and does not write through the pointers, which stay
    // valid for the whole call.
    unsafe { CredWriteW(&credential, 0) }.context("Cannot store the token")
}

pub fn read(name: &str) -> Result<Option<String>> {
    let mut found = std::ptr::null_mut::<CREDENTIALW>();
    // SAFETY: on success Windows allocates one CREDENTIALW, which is copied and then freed.
    unsafe {
        match CredReadW(&HSTRING::from(name), CRED_TYPE_GENERIC, None, &mut found) {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(None),
            Err(e) => return Err(e).context("Cannot read the stored token"),
        }
        let c = &*found;
        let bytes =
            std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec();
        CredFree(found.cast());
        Ok(Some(String::from_utf8(bytes).context("The stored token is damaged")?))
    }
}

pub fn delete(name: &str) -> Result<()> {
    // SAFETY: plain Win32 call with a string that outlives it.
    match unsafe { CredDeleteW(&HSTRING::from(name), CRED_TYPE_GENERIC, None) } {
        Err(e) if e.code() != ERROR_NOT_FOUND.to_hresult() => {
            Err(e).context("Cannot remove the stored token")
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_reads_and_deletes() {
        let name = format!("LectureNexus/test-{}", std::process::id());
        assert_eq!(read(&name).unwrap(), None);
        write(&name, "sample value").unwrap();
        assert_eq!(read(&name).unwrap().as_deref(), Some("sample value"));
        delete(&name).unwrap();
        delete(&name).unwrap();
        assert_eq!(read(&name).unwrap(), None);
    }
}
