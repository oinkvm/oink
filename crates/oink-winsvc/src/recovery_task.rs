//! Compare the parts of the fixed recovery task configured by the worker.
use oink_update::Error;
use roxmltree::{Document, Node};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const NS: &str = "http://schemas.microsoft.com/windows/2004/02/mit/task";

pub(crate) fn same_definition(submitted: &str, registered: &str) -> Result<bool, Error> {
    let submitted = Document::parse(submitted).map_err(|_| Error::Storage)?;
    let registered = Document::parse(registered).map_err(|_| Error::Storage)?;
    Ok(matches!(
        (Definition::read(submitted.root_element()), Definition::read(registered.root_element())),
        (Some(submitted), Some(registered)) if submitted == registered
    ))
}

#[derive(PartialEq, Eq)]
struct Definition<'a> {
    command: &'a str,
    arguments: &'a str,
    working_directory: &'a str,
    sid: &'a str,
    run_level: &'a str,
    boot_enabled: bool,
    boot_delay: &'a str,
    time_enabled: bool,
    start_second: i64,
    repeat_interval: &'a str,
    multiple_instances: &'a str,
    disallow_on_batteries: bool,
    stop_on_batteries: bool,
    start_when_available: bool,
    execution_time_limit: &'a str,
}

impl<'a> Definition<'a> {
    fn read(root: Node<'a, '_>) -> Option<Self> {
        if !root.has_tag_name((NS, "Task")) {
            return None;
        }
        let actions = child(root, "Actions")?;
        let principals = child(root, "Principals")?;
        let triggers = child(root, "Triggers")?;
        if actions.children().filter(Node::is_element).count() != 1
            || principals.children().filter(Node::is_element).count() != 1
            || triggers.children().filter(Node::is_element).count() != 2
        {
            return None;
        }
        let exec = child(actions, "Exec")?;
        let principal = child(principals, "Principal")?;
        if actions.attribute("Context")? != principal.attribute("id")? {
            return None;
        }
        let boot = child(triggers, "BootTrigger")?;
        let timer = child(triggers, "TimeTrigger")?;
        let settings = child(root, "Settings")?;
        // Scheduler returns a normalized definition, including reordered
        // elements, inferred defaults and local offsets. Its registered
        // StartBoundary has whole-second precision. Compare the scheduled
        // UTC second and the effective values of the properties we set.
        let start = OffsetDateTime::parse(value(timer, "StartBoundary")?.trim(), &Rfc3339).ok()?;
        Some(Self {
            command: value(exec, "Command")?,
            arguments: value(exec, "Arguments")?,
            working_directory: value(exec, "WorkingDirectory")?,
            sid: value(principal, "UserId")?.trim(),
            run_level: value(principal, "RunLevel")?.trim(),
            boot_enabled: boolean(boot, "Enabled", true)?,
            boot_delay: value(boot, "Delay")?.trim(),
            time_enabled: boolean(timer, "Enabled", true)?,
            start_second: start.unix_timestamp(),
            repeat_interval: value(child(timer, "Repetition")?, "Interval")?.trim(),
            // Scheduler's task schema defaults apply when COM omits a property.
            // https://learn.microsoft.com/windows/win32/taskschd/task-scheduler-schema
            multiple_instances: value(settings, "MultipleInstancesPolicy").unwrap_or("IgnoreNew").trim(),
            disallow_on_batteries: boolean(settings, "DisallowStartIfOnBatteries", true)?,
            stop_on_batteries: boolean(settings, "StopIfGoingOnBatteries", true)?,
            start_when_available: boolean(settings, "StartWhenAvailable", false)?,
            execution_time_limit: value(settings, "ExecutionTimeLimit")?.trim(),
        })
    }
}

fn child<'a, 'input: 'a>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    node.children().find(|node| node.has_tag_name((NS, name)))
}

fn value<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    child(node, name)?.text()
}

fn boolean(node: Node<'_, '_>, name: &str, default: bool) -> Option<bool> {
    let Some(node) = child(node, name) else {
        return Some(default);
    };
    match node.text()?.trim() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Sanitized submission and actual SYSTEM COM readback from Win10 22H2
    // and Win11 build 26200. Task identity and time have been replaced.
    const SUBMITTED: &str = include_str!("testdata/recovery-task-submitted.xml");
    const WIN10: &str = include_str!("testdata/recovery-task-win10.xml");
    const WIN11: &str = include_str!("testdata/recovery-task-win11.xml");

    #[test]
    fn accepts_the_normalized_tasks_returned_by_windows() {
        for (edition, registered) in [("Win10", WIN10), ("Win11", WIN11)] {
            assert!(same_definition(SUBMITTED, registered).unwrap(), "{edition}");
        }
    }

    #[test]
    fn rejects_changes_to_recovery_behavior() {
        for (old, new) in [
            ("worker.exe", "other.exe"),
            ("<Arguments>0123456789abcdef0123456789abcdef", "<Arguments>other"),
            ("</WorkingDirectory>", "other</WorkingDirectory>"),
            ("S-1-5-18", "S-1-5-19"),
            ("HighestAvailable", "LeastPrivilege"),
            ("Context=\"System\"", "Context=\"Unbound\""),
            ("BootTrigger", "LogonTrigger"),
            ("<Delay>PT30S", "<Delay>PT31S"),
            ("<BootTrigger>", "<BootTrigger><Enabled>false</Enabled>"),
            ("<TimeTrigger>", "<TimeTrigger><Enabled>false</Enabled>"),
            ("15:00:30+08:00", "15:00:31+08:00"),
            ("<Interval>PT1M", "<Interval>PT2M"),
            ("<MultipleInstancesPolicy>IgnoreNew", "<MultipleInstancesPolicy>Queue"),
            ("<DisallowStartIfOnBatteries>false", "<DisallowStartIfOnBatteries>true"),
            ("<StopIfGoingOnBatteries>false", "<StopIfGoingOnBatteries>true"),
            ("<StartWhenAvailable>true", "<StartWhenAvailable>false"),
            ("<ExecutionTimeLimit>PT30M", "<ExecutionTimeLimit>PT29M"),
            ("</Actions>", "<Exec><Command>second.exe</Command></Exec></Actions>"),
        ] {
            assert!(WIN10.contains(old), "fixture must contain {old}");
            assert!(!same_definition(SUBMITTED, &WIN10.replace(old, new)).unwrap(), "{new}");
        }
    }
}
