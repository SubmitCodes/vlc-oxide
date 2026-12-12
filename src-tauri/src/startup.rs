use crate::logger;

const LOGIN_ARG: &str = "--autostart";
const LOGIN_ARGS: &[&str] = &["--autostart", "--startup", "--launch-at-login", "--autorun"];
const RUN_VALUE_NAME: &str = "VLC Oxide";

pub fn was_launched_at_login() -> bool {
    std::env::args()
        .skip(1)
        .any(|arg| LOGIN_ARGS.contains(&arg.to_lowercase().as_str()))
}

pub fn is_portable() -> bool {
    if std::env::var("PORTABLE_EXECUTABLE_FILE")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
    {
        return true;
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            // NSIS installers place uninstall.exe beside the app executable.
            let has_uninstaller = dir.join("uninstall.exe").exists()
                || dir.join("Uninstall VLC Oxide.exe").exists();
            return !has_uninstaller;
        }
    }

    true
}

#[cfg(windows)]
pub fn set_start_at_login(enable: bool) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::RegKey;

    if cfg!(debug_assertions) || is_portable() {
        return;
    }

    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let expected = format!("\"{}\" {LOGIN_ARG}", exe.display());

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(run_key) = hkcu.open_subkey_with_flags(
        r"Software\Microsoft\Windows\CurrentVersion\Run",
        KEY_READ | KEY_WRITE,
    ) else {
        return;
    };

    let current: Option<String> = run_key.get_value(RUN_VALUE_NAME).ok();
    if enable {
        if current.as_deref() == Some(expected.as_str()) {
            return;
        }
        if let Err(err) = run_key.set_value(RUN_VALUE_NAME, &expected) {
            logger::error(format!("Failed to write start-at-login registry key: {err}"));
        } else {
            logger::info("Set start at login: true");
        }
    } else if current.is_some() {
        if let Err(err) = run_key.delete_value(RUN_VALUE_NAME) {
            logger::error(format!("Failed to delete start-at-login registry key: {err}"));
        } else {
            logger::info("Set start at login: false");
        }
    }
}

#[cfg(not(windows))]
pub fn set_start_at_login(_enable: bool) {}
