//! Scheduled tasks through the Task Scheduler's own interface.
//!
//! Not through the files below `System32\\Tasks`: an ordinary token may not read
//! that folder, and editing them behind the scheduler's back has no effect.

use serde::{Deserialize, Serialize};
use windows::Win32::System::Com::COINIT_MULTITHREADED;
use windows::Win32::System::TaskScheduler::{
    ITaskFolder, ITaskService, TASK_ENUM_HIDDEN, TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, Result};

use super::win32::com;

/// More tasks than this are not listed.
const MAX_TASKS: usize = 4096;
/// Longer texts are cut; no list shows more of them.
const MAX_TEXT: usize = 1024;

/// What the autoruns list shows of a task.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskDefinition {
    /// Folder and name without the leading backslash.
    pub path: String,
    pub enabled: bool,
    pub author: Option<String>,
    pub description: Option<String>,
    /// What the task runs, in order; never empty.
    pub actions: Vec<TaskAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskAction {
    Program {
        command: String,
        arguments: String,
    },
    /// A COM class.
    Class(String),
}

fn connect() -> Result<ITaskService> {
    com::ensure(COINIT_MULTITHREADED);
    let service: ITaskService = com::create(&TaskScheduler)?;
    let none = VARIANT::default();
    // SAFETY: the variants are live and empty: this machine, this user.
    unsafe { service.Connect(&none, &none, &none, &none)? };
    Ok(service)
}

/// Every task this token may see. Administrators see all of them.
pub fn list() -> Result<Vec<TaskDefinition>> {
    let service = connect()?;
    // SAFETY: the interface is connected.
    let mut folders = vec![unsafe { service.GetFolder(&BSTR::from("\\"))? }];
    let mut tasks = Vec::new();
    while let Some(folder) = folders.pop() {
        // One folder or task that cannot be read does not hide the others.
        folders.extend(subfolders(&folder).unwrap_or_default());
        tasks.extend(tasks_in(&folder).unwrap_or_default());
        if tasks.len() >= MAX_TASKS {
            tracing::warn!(MAX_TASKS, "the list of scheduled tasks is cut");
            break;
        }
    }
    Ok(tasks)
}

fn subfolders(folder: &ITaskFolder) -> Result<Vec<ITaskFolder>> {
    // SAFETY: live interfaces; the collection counts from 1.
    unsafe {
        let found = folder.GetFolders(0)?;
        Ok((1..=found.Count()?)
            .filter_map(|i| found.get_Item(&VARIANT::from(i)).ok())
            .collect())
    }
}

fn tasks_in(folder: &ITaskFolder) -> Result<Vec<TaskDefinition>> {
    // SAFETY: live interfaces; the collection counts from 1.
    unsafe {
        let found = folder.GetTasks(TASK_ENUM_HIDDEN.0)?;
        Ok((1..=found.Count()?)
            .filter_map(|i| {
                let task = found.get_Item(&VARIANT::from(i)).ok()?;
                let path = String::from_utf16_lossy(&task.Path().ok()?);
                let mut definition = parse(&path, &String::from_utf16_lossy(&task.Xml().ok()?))?;
                definition.enabled = task.Enabled().ok()?.as_bool();
                Some(definition)
            })
            .collect())
    }
}

/// Switch the task at `path` (without the leading backslash).
pub fn set_enabled(path: &str, enabled: bool) -> Result<()> {
    let service = connect()?;
    // SAFETY: live interfaces and arguments.
    unsafe {
        service
            .GetFolder(&BSTR::from("\\"))?
            .GetTask(&BSTR::from(format!("\\{path}")))?
            .SetEnabled(enabled.into())
    }
}

/// Permanently delete the task at `path` (without the leading backslash).
pub fn delete(path: &str) -> Result<()> {
    let service = connect()?;
    let (folder_path, name) = match path.rsplit_once('\\') {
        Some((folder, leaf)) => (format!("\\{folder}"), leaf),
        None => ("\\".to_string(), path),
    };
    // SAFETY: live interfaces and valid BSTR arguments.
    unsafe {
        service
            .GetFolder(&BSTR::from(folder_path))?
            .DeleteTask(&BSTR::from(name), 0)
    }
}

fn cut(text: &str) -> String {
    text.chars().take(MAX_TEXT).collect()
}

/// Read a task's XML. `None` when it is no task, or one that runs nothing.
pub fn parse(path: &str, xml: &str) -> Option<TaskDefinition> {
    let doc = roxmltree::Document::parse(xml.trim_start_matches('\u{feff}')).ok()?;
    let root = doc.root_element();
    if root.tag_name().name() != "Task" {
        return None;
    }
    let child = |node: roxmltree::Node<'_, '_>, name: &str| {
        node.children()
            .find(|n| n.tag_name().name() == name)
            .and_then(|n| n.text())
            .map(cut)
            .filter(|text| !text.is_empty())
    };
    let section = |name: &str| root.children().find(|n| n.tag_name().name() == name);

    let actions: Vec<_> = section("Actions")?
        .children()
        .filter_map(|action| match action.tag_name().name() {
            "Exec" => Some(TaskAction::Program {
                command: child(action, "Command")?,
                arguments: child(action, "Arguments").unwrap_or_default(),
            }),
            "ComHandler" => child(action, "ClassId").map(TaskAction::Class),
            _ => None,
        })
        .collect();
    if actions.is_empty() {
        return None;
    }
    let info = section("RegistrationInfo");
    Some(TaskDefinition {
        path: path.trim_start_matches('\\').to_string(),
        enabled: section("Settings")
            .and_then(|s| child(s, "Enabled"))
            .as_deref()
            != Some("false"),
        author: info.and_then(|info| child(info, "Author")),
        description: info.and_then(|info| child(info, "Description")),
        actions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Author>TEST</Author><Description>Helper</Description></RegistrationInfo>
  <Triggers/>
  <Settings><Enabled>false</Enabled></Settings>
  <Actions>
    <Exec><Command>C:\first.exe</Command></Exec>
    <Exec><Command>C:\second.exe</Command><Arguments>/q</Arguments></Exec>
    <ComHandler><ClassId>{00000000-0000-0000-0000-000000000001}</ClassId></ComHandler>
  </Actions>
</Task>"#;

    #[test]
    fn a_task_is_read_with_all_its_actions() {
        let task = parse(r"\Vendor\Update", XML).expect("a task");
        assert_eq!(task.path, r"Vendor\Update");
        assert!(!task.enabled);
        assert_eq!(task.author.as_deref(), Some("TEST"));
        assert_eq!(task.description.as_deref(), Some("Helper"));
        assert_eq!(
            task.actions,
            [
                TaskAction::Program {
                    command: r"C:\first.exe".into(),
                    arguments: String::new()
                },
                TaskAction::Program {
                    command: r"C:\second.exe".into(),
                    arguments: "/q".into()
                },
                TaskAction::Class("{00000000-0000-0000-0000-000000000001}".into()),
            ]
        );
    }

    #[test]
    fn other_xml_and_tasks_without_an_action_are_no_entries() {
        assert!(parse("x", "<Configuration><Data/></Configuration>").is_none());
        assert!(parse("x", "<Task><Actions/></Task>").is_none());
        assert!(parse("x", "not xml").is_none());
        let on = parse(
            "x",
            "<Task><Actions><Exec><Command>a</Command></Exec></Actions></Task>",
        );
        assert!(on.expect("a task").enabled, "on unless it says otherwise");
    }

    /// Regression: the list came from the task files, which an ordinary token
    /// cannot read, so the page claimed that there are no scheduled tasks.
    #[test]
    fn tasks_are_listed_without_administrator_rights() {
        if crate::in_agent_sandbox() {
            eprintln!("skipping: requires the Task Scheduler");
            return;
        }
        let tasks = list().expect("task list");
        assert!(
            tasks
                .iter()
                .any(|task| task.path.starts_with(r"Microsoft\Windows\"))
        );
    }

    /// Creates a task of its own that never runs, and deletes it again.
    #[test]
    #[ignore = "registers a scheduled task for the current user"]
    fn live_a_task_is_switched_off_and_on() {
        use windows::Win32::System::TaskScheduler::{TASK_CREATE, TASK_LOGON_INTERACTIVE_TOKEN};
        let name = format!("TaskManTest-{}", std::process::id());
        let service = connect().expect("task service");
        let none = VARIANT::default();
        // SAFETY: live interfaces and arguments.
        let root = unsafe { service.GetFolder(&BSTR::from("\\")) }.expect("root folder");
        // SAFETY: as above.
        unsafe {
            root.RegisterTask(
                &BSTR::from(name.as_str()),
                &BSTR::from(XML.replace("<Enabled>false</Enabled>", "")),
                TASK_CREATE.0,
                &none,
                &none,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &none,
            )
        }
        .expect("register");
        let state = || {
            let tasks = list().expect("task list");
            tasks
                .into_iter()
                .find(|t| t.path == name)
                .map(|t| t.enabled)
        };
        let before = state();
        let off = set_enabled(&name, false).map(|()| state());
        let on = set_enabled(&name, true).map(|()| state());
        // SAFETY: live interface and argument.
        unsafe { root.DeleteTask(&BSTR::from(name.as_str()), 0) }.expect("delete");
        assert_eq!(before, Some(true));
        assert_eq!(off.expect("switch off"), Some(false));
        assert_eq!(on.expect("switch on"), Some(true));
        assert_eq!(state(), None);
    }
}
