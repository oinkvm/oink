//! This device's name: the user's own, or the computer name while none is set.
use super::*;

/// Fifty characters always fit the 200 bytes that discovery can carry.
const MAX_CHARS: usize = 50;

/// `None` follows the computer name. Blank input and the computer name itself
/// are not a name of the user's own.
fn custom_name(name: Option<String>, computer: &str) -> api::ApiResult<Option<String>> {
    let name = name.map(|name| name.trim().to_owned()).unwrap_or_default();
    if name.is_empty() || name == computer {
        return Ok(None);
    }
    if name.chars().count() > MAX_CHARS || name.chars().any(char::is_control) {
        return Err(api::ApiError::InvalidArgument {
            message: "Device name must be at most 50 printable characters".into(),
        });
    }
    Ok(Some(name))
}

impl Node {
    pub(crate) fn computer_name(&self) -> String {
        lock(&self.inner.computer_name).clone()
    }

    pub(crate) fn rename_device(&self, name: Option<String>) -> api::ApiResult<()> {
        let _gate = self.owner_gate();
        self.link_config()?;
        let computer = self.computer_name();
        let custom = custom_name(name, &computer)?;
        lock(&self.inner.config)
            .set_custom_device_name(custom, &computer)
            .map_err(|_| api::ApiError::PersistenceFailed)?;
        self.publish_owner_preferences()
            .map(|_| ())
            .map_err(|reason| api::ApiError::InvalidState {
                message: format!("Device name was saved but not published: {reason:?}"),
            })
    }

    /// The operating system reported its current computer name.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn computer_name_observed(&self, name: String) -> anyhow::Result<()> {
        let _gate = self.owner_gate();
        {
            let mut current = lock(&self.inner.computer_name);
            if *current == name {
                return Ok(());
            }
            current.clone_from(&name);
        }
        let followed = lock(&self.inner.config).follow_computer_name(&name)?;
        if followed {
            self.publish_owner_preferences()
                .map_err(|reason| anyhow::anyhow!("publish computer name: {reason:?}"))?;
        } else {
            // The settings page still offers the new computer name.
            self.emit_group();
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub(super) fn start_computer_name_observer(&self) {
        let Some(mut changes) = crate::computer_name::subscribe() else {
            tracing::warn!("computer name changes are not observable; a new name applies at the next start");
            return;
        };
        let mut stop = self.stop_receiver();
        let node = self.clone();
        let task = tokio::spawn(async move {
            loop {
                // The first pass covers a change between startup and the subscription.
                let current = node.clone();
                let observed = tokio::task::spawn_blocking(move || {
                    current.computer_name_observed(crate::config::system_device_name())
                });
                if let Ok(Err(error)) = observed.await {
                    tracing::warn!(%error, "new computer name was not applied");
                }
                tokio::select! {
                    _ = stop.changed() => break,
                    changed = changes.changed() => if changed.is_err() { break },
                }
            }
        });
        lock(&self.inner.tasks).push(task);
    }
}

#[cfg(test)]
#[test]
fn only_a_distinct_printable_name_is_the_users_own() {
    let custom = |name: &str| custom_name(Some(name.into()), "My PC");
    assert_eq!(custom_name(None, "My PC").unwrap(), None);
    for blank in ["", "   ", "\u{3000}", " My PC "] {
        assert_eq!(custom(blank).unwrap(), None);
    }
    assert_eq!(custom("  Studio  ").unwrap().as_deref(), Some("Studio"));
    let longest = "\u{1f600}".repeat(MAX_CHARS);
    assert_eq!(longest.len(), 200);
    assert_eq!(custom(&longest).unwrap(), Some(longest));
    assert!(custom(&"a".repeat(MAX_CHARS + 1)).is_err());
    assert!(custom("two\nlines").is_err());
}
