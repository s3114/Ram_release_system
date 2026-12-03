use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR,
};

use crate::error::{AppError, Result};

/// Protected DACL allowing full control to SYSTEM and Administrators, and read+traverse only to Users.
pub const PROGRAM_DATA_SDDL: &str = "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)";

struct SecurityDescriptorGuard(PSECURITY_DESCRIPTOR);

impl Drop for SecurityDescriptorGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            // SAFETY: `self.0` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0 .0)));
            }
        }
    }
}

/// Applies the locked-down `%ProgramData%\RamRelease` ACL:
/// Administrators & SYSTEM have full control; standard Users have read+execute (traverse) only.
pub fn apply_program_data_acl(dir: &Path) -> Result<()> {
    apply_sddl_acl(dir, PROGRAM_DATA_SDDL)
}

/// Applies an arbitrary SDDL DACL to a file/directory path using Win32 Security APIs.
pub fn apply_sddl_acl(target: &Path, sddl: &str) -> Result<()> {
    let sddl_wide = to_wide(sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();

    // SAFETY: `sddl_wide` is null-terminated UTF-16 and `sd` receives a `LocalAlloc`-allocated descriptor.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_wide.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .map_err(|err| AppError::Win32 {
            operation: "ConvertStringSecurityDescriptorToSecurityDescriptorW".to_string(),
            code: err.code().0 as u32,
            message: err.message(),
        })?;
    }
    let _guard = SecurityDescriptorGuard(sd);

    let mut dacl_present = false.into();
    let mut dacl_defaulted = false.into();
    let mut pdacl: *mut ACL = std::ptr::null_mut();

    // SAFETY: `sd` is valid until `_guard` drops; `pdacl` points inside `sd`.
    unsafe {
        GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut pdacl, &mut dacl_defaulted).map_err(
            |err| AppError::Win32 {
                operation: "GetSecurityDescriptorDacl".to_string(),
                code: err.code().0 as u32,
                message: err.message(),
            },
        )?;
    }

    if !dacl_present.as_bool() || pdacl.is_null() {
        return Err(AppError::State(
            "セキュリティ記述子から DACL を取得できませんでした。".to_string(),
        ));
    }

    let path_str = target.to_string_lossy();
    let path_wide = to_wide(&path_str);

    // SAFETY: `path_wide` is null-terminated UTF-16 and `pdacl` points to a valid DACL inside `sd`.
    let err = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(path_wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(pdacl),
            None,
        )
    };

    if err != ERROR_SUCCESS {
        let win_err = windows::core::Error::from_hresult(windows::core::HRESULT::from_win32(err.0));
        return Err(AppError::Win32 {
            operation: format!("SetNamedSecurityInfoW({})", target.display()),
            code: err.0,
            message: win_err.message(),
        });
    }

    Ok(())
}

/// Returns `true` when `exe_path` resides under a standard admin-protected OS directory
/// (`Program Files`, `Program Files (x86)`, or `Windows`).
pub fn is_secure_helper_location(exe_path: &Path) -> bool {
    let normalized = exe_path.to_string_lossy().to_ascii_lowercase();
    let roots = [
        std::env::var("ProgramFiles").ok(),
        std::env::var("ProgramFiles(x86)").ok(),
        std::env::var("SystemRoot").ok(),
    ];

    roots.into_iter().flatten().any(|root| {
        let mut prefix = root.to_ascii_lowercase();
        if !prefix.ends_with('\\') {
            prefix.push('\\');
        }
        normalized.starts_with(&prefix)
    })
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
