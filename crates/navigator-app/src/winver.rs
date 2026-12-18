//! Keep the "Installed apps" version of Windows in step with the running version.
//!
//! The NSIS installer writes `DisplayVersion` once. A self-update only swaps the exe, so the
//! value stays old. At each start the app corrects it, but only for the install that it runs from.

#[cfg(any(windows, test))]
use std::path::Path;

/// Make a path comparable: no quotes, no `\\?\` prefix, one separator, no trailing separator, lower case.
#[cfg(any(windows, test))]
fn normalize(path: &str) -> String {
    let path = path.trim().trim_matches('"');
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    path.replace('/', r"\")
        .trim_end_matches('\\')
        .to_lowercase()
}

/// Is the entry ours (same folder as the running exe) and does it show another version?
#[cfg(any(windows, test))]
fn needs_write(
    install_location: &str,
    exe_dir: &Path,
    display_version: Option<&str>,
    version: &str,
) -> bool {
    normalize(install_location) == normalize(&exe_dir.to_string_lossy())
        && display_version != Some(version)
}

/// On Windows: correct `DisplayVersion` of the installer entry. Other systems: do nothing.
pub fn sync_uninstall_entry() {
    #[cfg(windows)]
    {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let Some(dir) = exe.parent() else {
            return;
        };
        match registry::sync(registry::UNINSTALL_KEY, dir, env!("CARGO_PKG_VERSION")) {
            Ok(true) => tracing::info!("The Installed apps version is now up to date"),
            Ok(false) => {}
            Err(e) => tracing::warn!(error = %e, "Cannot update the Installed apps version"),
        }
    }
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "The Win32 registry calls have no safe wrapper. Each block has a SAFETY comment."
)]
mod registry {
    use super::needs_write;
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ,
        RegCloseKey, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    };

    /// The key that the cargo-packager NSIS template writes (per-user install).
    pub const UNINSTALL_KEY: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Uninstall\MQTT Navigator";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// An open key. It closes at drop.
    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a key that `RegOpenKeyExW` (or the test) opened. It closes once.
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn get_string(key: &Key, name: &str) -> Option<String> {
        let name = wide(name);
        let mut bytes = 0u32;
        // SAFETY: `name` ends with NUL. A null data pointer asks for the size only.
        let rc = unsafe {
            RegGetValueW(
                key.0,
                null(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                null_mut(),
                &mut bytes,
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        // One unit more: room for a NUL if the stored text has none.
        let mut buf = vec![0u16; bytes as usize / 2 + 1];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: `buf` holds `bytes` writable bytes. `name` ends with NUL.
        let rc = unsafe {
            RegGetValueW(
                key.0,
                null(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }

    pub fn set_string(key: HKEY, name: &str, value: &str) -> Result<(), u32> {
        let (name, value) = (wide(name), wide(value));
        // SAFETY: `name` and `value` end with NUL. The size in bytes counts that NUL.
        let rc = unsafe {
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        };
        if rc == ERROR_SUCCESS { Ok(()) } else { Err(rc) }
    }

    /// `Ok(true)`: the version was written. `Ok(false)`: no key, another install, or already right.
    pub fn sync(subkey: &str, exe_dir: &Path, version: &str) -> Result<bool, String> {
        let sub = wide(subkey);
        let mut raw: HKEY = null_mut();
        // SAFETY: `sub` ends with NUL. `raw` is a valid out pointer.
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                sub.as_ptr(),
                0,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                &mut raw,
            )
        };
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        if rc != ERROR_SUCCESS {
            return Err(format!("RegOpenKeyExW failed with code {rc}"));
        }
        let key = Key(raw);
        let Some(location) = get_string(&key, "InstallLocation") else {
            return Ok(false);
        };
        let shown = get_string(&key, "DisplayVersion");
        if !needs_write(&location, exe_dir, shown.as_deref(), version) {
            return Ok(false);
        }
        set_string(key.0, "DisplayVersion", version)
            .map_err(|rc| format!("RegSetValueExW failed with code {rc}"))?;
        Ok(true)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::System::Registry::{
            KEY_ALL_ACCESS, REG_OPTION_NON_VOLATILE, RegCreateKeyExW, RegDeleteTreeW,
        };

        /// A test key that is gone at drop.
        struct TestKey(String);

        impl Drop for TestKey {
            fn drop(&mut self) {
                // SAFETY: the sub key path ends with NUL.
                unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&self.0).as_ptr()) };
            }
        }

        fn read(subkey: &str, name: &str) -> Option<String> {
            let sub = wide(subkey);
            let mut raw: HKEY = null_mut();
            // SAFETY: `sub` ends with NUL. `raw` is a valid out pointer.
            let rc = unsafe {
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    sub.as_ptr(),
                    0,
                    KEY_QUERY_VALUE,
                    &mut raw,
                )
            };
            assert_eq!(rc, ERROR_SUCCESS);
            get_string(&Key(raw), name)
        }

        #[test]
        fn sync_writes_only_for_the_same_install_folder() {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let subkey = format!(
                r"Software\mqtt-navigator-test-{}-{nanos}",
                std::process::id()
            );
            let _cleanup = TestKey(subkey.clone());
            let dir = tempfile::tempdir().expect("temp dir");
            let sub = wide(&subkey);
            let mut raw: HKEY = null_mut();
            // SAFETY: `sub` ends with NUL. The null pointers are allowed (class, security,
            // disposition). `raw` is a valid out pointer.
            let rc = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    sub.as_ptr(),
                    0,
                    null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_ALL_ACCESS,
                    null(),
                    &mut raw,
                    null_mut(),
                )
            };
            assert_eq!(rc, ERROR_SUCCESS);
            let key = Key(raw);
            // The NSIS template writes the folder with quotes.
            let quoted = format!("\"{}\"", dir.path().display());
            set_string(key.0, "InstallLocation", &quoted).expect("InstallLocation");
            set_string(key.0, "DisplayVersion", "0.0.1").expect("DisplayVersion");
            drop(key);

            let other = tempfile::tempdir().expect("other dir");
            assert_eq!(sync(&subkey, other.path(), "9.9.9"), Ok(false));
            assert_eq!(read(&subkey, "DisplayVersion").as_deref(), Some("0.0.1"));

            assert_eq!(sync(&subkey, dir.path(), "9.9.9"), Ok(true));
            assert_eq!(read(&subkey, "DisplayVersion").as_deref(), Some("9.9.9"));
            assert_eq!(sync(&subkey, dir.path(), "9.9.9"), Ok(false));

            assert_eq!(
                sync(r"Software\mqtt-navigator-test-missing", dir.path(), "1"),
                Ok(false)
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: &str = "0.2.15";

    fn run(loc: &str, dir: &str, shown: Option<&str>) -> bool {
        needs_write(loc, Path::new(dir), shown, V)
    }

    #[test]
    fn writes_for_the_same_folder_with_an_old_version() {
        assert!(run(r"C:\Apps\Nav", r"C:\Apps\Nav", Some("0.2.14")));
    }

    #[test]
    fn strips_quotes() {
        assert!(run(r#""C:\Apps\Nav""#, r"C:\Apps\Nav", Some("0.2.14")));
    }

    #[test]
    fn ignores_case_and_trailing_separator() {
        assert!(run(r"c:\apps\NAV\", r"C:\Apps\Nav", Some("0.2.14")));
        assert!(run(r"C:/Apps/Nav", r"C:\Apps\Nav\", Some("0.2.14")));
        assert!(run(r"\\?\C:\Apps\Nav", r"C:\Apps\Nav", Some("0.2.14")));
    }

    #[test]
    fn leaves_another_folder() {
        assert!(!run(r"C:\Apps\Other", r"C:\Apps\Nav", Some("0.2.14")));
        assert!(!run(r"C:\Apps\Nav\bin", r"C:\Apps\Nav", None));
    }

    #[test]
    fn leaves_the_same_version() {
        assert!(!run(r"C:\Apps\Nav", r"C:\Apps\Nav", Some(V)));
    }

    #[test]
    fn writes_a_missing_value() {
        assert!(run(r"C:\Apps\Nav", r"C:\Apps\Nav", None));
    }
}
