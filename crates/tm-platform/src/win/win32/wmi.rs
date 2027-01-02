//! Permanent WMI event consumers.

use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoSetProxyBlanket, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WbemLocator,
};
use windows::core::{BSTR, HSTRING, PCWSTR, Result};

use super::com;

/// How long WMI may take for the next instance.
const WAIT_MS: i32 = 5_000;
const MAX_CONSUMERS: usize = 256;

pub struct EventConsumer {
    pub class: &'static str,
    pub name: String,
    /// The command line, the script file, or the script itself.
    pub command: String,
}

/// The consumers that run a program or a script.
pub fn event_consumers() -> Result<Vec<EventConsumer>> {
    com::ensure(COINIT_MULTITHREADED);
    let locator: IWbemLocator = com::create(&WbemLocator)?;
    let none = BSTR::new();
    // SAFETY: live interfaces and arguments; the optional ones are absent.
    let services: IWbemServices = unsafe {
        let services = locator.ConnectServer(
            &BSTR::from(r"root\subscription"),
            &none,
            &none,
            &none,
            0,
            &none,
            None,
        )?;
        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )?;
        services
    };
    let mut consumers = Vec::new();
    for (class, values) in [
        (
            "CommandLineEventConsumer",
            ["CommandLineTemplate", "ExecutablePath"],
        ),
        (
            "ActiveScriptEventConsumer",
            ["ScriptFileName", "ScriptText"],
        ),
    ] {
        for object in instances(&services, class)? {
            let Some(name) = text(&object, "Name") else {
                continue;
            };
            let command = values.iter().find_map(|value| text(&object, value));
            consumers.push(EventConsumer {
                class,
                name,
                command: command.unwrap_or_default(),
            });
        }
    }
    Ok(consumers)
}

fn instances(services: &IWbemServices, class: &str) -> Result<Vec<IWbemClassObject>> {
    let mut found = Vec::new();
    // SAFETY: live interface and arguments; `next` and `count` are outputs, and
    // `next` holds the one object that `count` reports.
    unsafe {
        let list = services.ExecQuery(
            &BSTR::from("WQL"),
            &BSTR::from(format!("SELECT * FROM {class}")),
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        )?;
        while found.len() < MAX_CONSUMERS {
            let mut next = [None];
            let mut count = 0;
            list.Next(WAIT_MS, &mut next, &mut count).ok()?;
            let [Some(object)] = next else {
                break;
            };
            found.push(object);
        }
    }
    Ok(found)
}

fn text(object: &IWbemClassObject, name: &str) -> Option<String> {
    let mut value = VARIANT::default();
    // SAFETY: a live interface, a NUL-terminated name and a live output.
    unsafe { object.Get(&HSTRING::from(name), 0, &mut value, None, None) }.ok()?;
    let text = String::from_utf16_lossy(&BSTR::try_from(&value).ok()?);
    (!text.trim().is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumers_can_be_read() {
        if crate::in_agent_sandbox() {
            eprintln!("skipping: requires WMI");
            return;
        }
        // Usually there are none. An administrator may have closed the
        // namespace to others, which is an answer as well.
        match event_consumers() {
            Ok(consumers) => assert!(consumers.iter().all(|c| !c.name.is_empty())),
            Err(error) => assert_eq!(error.code().0 as u32, 0x8004_1003, "{error}"),
        }
    }
}
