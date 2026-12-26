//! Read the user's UI language independently of the embedded browser profile.
use oink_agent::config::UiLanguage;

#[cfg(target_os = "macos")]
pub fn preferred_languages() -> Vec<String> {
    objc2_foundation::NSLocale::preferredLanguages()
        .iter()
        .map(|s| s.to_string())
        .collect()
}

#[cfg(windows)]
pub fn preferred_languages() -> Vec<String> {
    use windows::{
        Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME},
        core::PWSTR,
    };
    let read = || -> windows::core::Result<Vec<String>> {
        let (mut count, mut length) = (0, 0);
        // Windows returns an ordered MULTI_SZ. Query its size before providing
        // storage; WebView2's profile language can remain English on Chinese OSes.
        // SAFETY: the sizing call writes only the two valid scalar outputs.
        unsafe {
            GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut length)?;
        }
        let mut buffer = vec![0u16; length as usize];
        // SAFETY: the writable UTF-16 buffer has the capacity just returned by
        // the API; length supplies that capacity and receives the used size.
        unsafe {
            GetUserPreferredUILanguages(
                MUI_LANGUAGE_NAME,
                &mut count,
                Some(PWSTR(buffer.as_mut_ptr())),
                &mut length,
            )?;
        }
        Ok(buffer[..length as usize]
            .split(|c| *c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect())
    };
    read().unwrap_or_else(|error| {
        tracing::warn!(%error, "preferred UI languages unavailable");
        Vec::new()
    })
}

pub fn auto_language() -> UiLanguage {
    UiLanguage::Auto.resolve(preferred_languages().first().map(String::as_str).unwrap_or(""))
}

#[cfg(windows)]
pub fn startup_language() -> UiLanguage {
    use std::io::Read;
    let read = || {
        let path = oink_foundation::paths::data_dir().join(oink_agent::config::SETTINGS_FILE);
        let file = std::fs::File::open(path).ok()?;
        let value: serde_json::Value = serde_json::from_reader(file.take(8 * 1024 * 1024)).ok()?;
        if value.get("schema")?.as_u64()? != 1 {
            return None;
        }
        serde_json::from_value::<UiLanguage>(value.get("local")?.get("ui_language")?.clone()).ok()
    };
    match read().unwrap_or_default() {
        UiLanguage::Auto => auto_language(),
        language => language,
    }
}

pub fn initialization_script() -> String {
    // Initialization scripts run before the frontend imports i18n, avoiding an
    // English first render or a second asynchronous language-setting command.
    format!(
        "Object.defineProperty(window, '__OINK_SYSTEM_LANGUAGES__', {{value: {}}});",
        serde_json::to_string(&preferred_languages()).expect("language strings are JSON")
    )
}

#[cfg(windows)]
pub fn startup_language_script() -> String {
    format!(
        "Object.defineProperty(window, '__OINK_STARTUP_LANGUAGE__', {{value: {}}});",
        serde_json::to_string(&startup_language()).expect("UI language is JSON")
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_preference_list_is_available_before_frontend_startup() {
        let languages = super::preferred_languages();
        assert!(!languages.is_empty());
        assert!(super::initialization_script().contains(&serde_json::to_string(&languages).unwrap()));
        assert_eq!(
            super::auto_language(),
            oink_agent::config::UiLanguage::Auto.resolve(&languages[0])
        );
    }
}
