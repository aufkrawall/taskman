//! Windows services via the Service Control Manager.

use tm_core::error::{Result, TmError};
use tm_core::i18n::{self, K};
use tm_core::model::*;
use windows::Win32::System::Services as scm;

use super::win32::scm::{Manager, Service};

pub fn list_services() -> Result<Vec<ServiceInfo>> {
    let started = std::time::Instant::now();
    let manager = open_manager()?;
    let out: Vec<ServiceInfo> = manager
        .services(scm::SERVICE_WIN32, scm::SERVICE_STATE_ALL)
        .map_err(|error| TmError::platform("EnumServicesStatusExW", error.to_string()))?
        .iter()
        .map(|entry| ServiceInfo {
            name: entry.name,
            display_name: entry.display_name,
            description: String::new(),
            pid: Some(entry.status.dwProcessId).filter(|pid| *pid != 0),
            status: map_status(entry.status.dwCurrentState.0),
            group: String::new(),
            startup_type: String::new(),
            account: String::new(),
        })
        .collect();

    tracing::debug!(
        count = out.len(),
        ms = started.elapsed().as_millis() as u64,
        "services enumerated"
    );
    Ok(enrich(&manager, &out))
}

fn open_manager() -> Result<Manager> {
    Manager::connect(scm::SC_MANAGER_ENUMERATE_SERVICE)
        .map_err(|e| TmError::platform("OpenSCManagerW", e.to_string()))
}

/// Fill description/startup-type/group/account. Failures degrade to "".
fn enrich(manager: &Manager, services: &[ServiceInfo]) -> Vec<ServiceInfo> {
    services
        .iter()
        .map(|service| {
            let mut info = service.clone();
            if let Ok(service) = manager.open(&service.name, scm::SERVICE_QUERY_CONFIG) {
                read_config(&service, &mut info);
            }
            info
        })
        .collect()
}

fn read_config(service: &Service, info: &mut ServiceInfo) {
    if let Some(config) = service.config() {
        let mut startup = start_type_label(config.get().dwStartType.0).to_string();
        info.group = config.text(config.get().lpLoadOrderGroup);
        info.account = config.text(config.get().lpServiceStartName);

        // Detect Delayed Auto-Start for Automatic services.
        if config.get().dwStartType == scm::SERVICE_AUTO_START
            && service
                .config2::<scm::SERVICE_DELAYED_AUTO_START_INFO>(
                    scm::SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
                )
                .is_some_and(|delayed| delayed.get().fDelayedAutostart.as_bool())
        {
            startup.push_str(i18n::tr(K::StartupDelayedSuffix));
        }

        // Detect Trigger-Start services (e.g. Manual (Trigger Start)).
        if !startup.is_empty()
            && service
                .config2::<scm::SERVICE_TRIGGER_INFO>(scm::SERVICE_CONFIG_TRIGGER_INFO)
                .is_some_and(|triggers| triggers.get().cTriggers > 0)
        {
            startup.push_str(i18n::tr(K::StartupTriggerSuffix));
        }

        info.startup_type = startup;
    }
    if let Some(description) =
        service.config2::<scm::SERVICE_DESCRIPTIONW>(scm::SERVICE_CONFIG_DESCRIPTION)
    {
        info.description = description.text(description.get().lpDescription);
    }
}

fn start_type_label(t: u32) -> &'static str {
    let auto = scm::SERVICE_AUTO_START.0;
    let demand = scm::SERVICE_DEMAND_START.0;
    let disabled = scm::SERVICE_DISABLED.0;
    let boot = scm::SERVICE_BOOT_START.0;
    let system = scm::SERVICE_SYSTEM_START.0;
    if t == auto {
        i18n::tr(K::StartupAutomatic)
    } else if t == demand {
        i18n::tr(K::StartupManual)
    } else if t == disabled {
        i18n::tr(K::StartupDisabled)
    } else if t == boot {
        i18n::tr(K::StartupBoot)
    } else if t == system {
        i18n::tr(K::StartupSystem)
    } else {
        ""
    }
}

pub(crate) fn map_status(state: u32) -> ServiceStatus {
    let stopped = scm::SERVICE_STOPPED.0;
    let start_p = scm::SERVICE_START_PENDING.0;
    let stop_p = scm::SERVICE_STOP_PENDING.0;
    let running = scm::SERVICE_RUNNING.0;
    let cont_p = scm::SERVICE_CONTINUE_PENDING.0;
    let pause_p = scm::SERVICE_PAUSE_PENDING.0;
    let paused = scm::SERVICE_PAUSED.0;
    if state == stopped {
        ServiceStatus::Stopped
    } else if state == start_p {
        ServiceStatus::StartPending
    } else if state == stop_p {
        ServiceStatus::StopPending
    } else if state == running {
        ServiceStatus::Running
    } else if state == cont_p {
        ServiceStatus::ContinuePending
    } else if state == pause_p {
        ServiceStatus::PausePending
    } else if state == paused {
        ServiceStatus::Paused
    } else {
        ServiceStatus::Unknown
    }
}

pub fn control_service(name: &str, action: crate::actions::ServiceAction) -> Result<()> {
    use crate::actions::ServiceAction::*;

    let access = match action {
        Start => scm::SERVICE_START | scm::SERVICE_QUERY_STATUS,
        Stop => scm::SERVICE_STOP | scm::SERVICE_QUERY_STATUS,
        Restart => scm::SERVICE_START | scm::SERVICE_STOP | scm::SERVICE_QUERY_STATUS,
    };
    let service = open_manager()?
        .open(name, access)
        .map_err(|e| TmError::platform("OpenServiceW", e.to_string()))?;

    execute_service_action(
        action,
        |label| service.start().map_err(wrap(label)),
        |status| service.stop(status),
        |err| err.code() == windows::Win32::Foundation::ERROR_SERVICE_NOT_ACTIVE.to_hresult(),
        |label, err| wrap(label)(err),
        |states, timeout| wait_state(&service, states, timeout),
    )
}

fn execute_service_action<E>(
    action: crate::actions::ServiceAction,
    mut start_service: impl FnMut(&'static str) -> Result<()>,
    mut control_stop: impl FnMut(&mut scm::SERVICE_STATUS) -> std::result::Result<(), E>,
    is_not_active: impl Fn(&E) -> bool,
    wrap_stop_err: impl Fn(&'static str, E) -> TmError,
    mut wait_for_state: impl FnMut(&[u32], u64) -> Result<()>,
) -> Result<()> {
    use crate::actions::ServiceAction::*;
    match action {
        Start => {
            start_service("StartServiceW")?;
            wait_for_state(&[scm::SERVICE_RUNNING.0], 10)?;
        }
        Stop => {
            let mut status = scm::SERVICE_STATUS::default();
            control_stop(&mut status).map_err(|err| wrap_stop_err("ControlService(stop)", err))?;
            wait_for_state(&[scm::SERVICE_STOPPED.0], 15)?;
        }
        Restart => {
            let mut status = scm::SERVICE_STATUS::default();
            match control_stop(&mut status) {
                Ok(()) => {}
                Err(err) if is_not_active(&err) => {}
                Err(err) => return Err(wrap_stop_err("ControlService(restart stop)", err)),
            }
            wait_for_state(&[scm::SERVICE_STOPPED.0], 15)?;
            start_service("StartServiceW(restart)")?;
            wait_for_state(&[scm::SERVICE_RUNNING.0], 10)?;
        }
    }
    Ok(())
}

fn wrap(ctx: &'static str) -> impl Fn(windows::core::Error) -> TmError {
    move |e| TmError::platform(ctx, format!("{e}"))
}

/// Poll service state until it reaches one of `wanted` or timeout.
fn wait_state(service: &Service, wanted: &[u32], timeout_s: u64) -> Result<()> {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(timeout_s);
    loop {
        if service
            .status()
            .is_ok_and(|status| wanted.contains(&status.dwCurrentState.0))
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
        if Instant::now() > deadline {
            return Err(TmError::platform("service wait", "timeout"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::ServiceAction;

    #[test]
    fn stop_action_supplies_writable_status_and_waits_for_stopped() {
        let mut waited = Vec::new();
        let res = execute_service_action(
            ServiceAction::Stop,
            |_| unreachable!("start must not be called for Stop"),
            |status| {
                // Verify caller passed writable SERVICE_STATUS storage.
                status.dwCurrentState = scm::SERVICE_STOPPED;
                Ok::<(), u32>(())
            },
            |_| false,
            |ctx, err| TmError::platform(ctx, format!("code={err}")),
            |states, timeout| {
                waited.push((states.to_vec(), timeout));
                Ok(())
            },
        );
        assert!(res.is_ok());
        assert_eq!(waited, vec![(vec![scm::SERVICE_STOPPED.0], 15)]);
    }

    #[test]
    fn restart_preserves_control_stop_error_when_not_already_stopped() {
        let mut waited = false;
        let mut started = false;
        let res = execute_service_action(
            ServiceAction::Restart,
            |_| {
                started = true;
                Ok(())
            },
            |_status| Err(5u32), // ERROR_ACCESS_DENIED
            |err| *err == 1062,  // ERROR_SERVICE_NOT_ACTIVE
            |ctx, err| TmError::platform(ctx, format!("access denied: {err}")),
            |_, _| {
                waited = true;
                Ok(())
            },
        );
        assert!(matches!(res, Err(TmError::Platform { .. })));
        assert!(
            !waited,
            "restart must fail fast instead of waiting on failed stop"
        );
        assert!(!started, "restart must not start after failed stop");
    }

    #[test]
    fn a_refused_stop_stays_recognizable_after_the_broker_relays_it_as_text() {
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_SERVICE_CONTROL};

        let relayed = |code: windows::Win32::Foundation::WIN32_ERROR| {
            let local = wrap("ControlService(stop)")(code.to_hresult().into());
            TmError::platform("core service", local.to_string())
        };
        assert!(crate::actions::is_stop_refused(&relayed(
            ERROR_INVALID_SERVICE_CONTROL
        )));
        assert!(!crate::actions::is_stop_refused(&relayed(
            ERROR_ACCESS_DENIED
        )));
    }

    #[test]
    fn restart_proceeds_when_service_is_already_stopped() {
        let steps = std::cell::RefCell::new(Vec::new());
        let res = execute_service_action(
            ServiceAction::Restart,
            |label| {
                steps.borrow_mut().push(format!("start:{label}"));
                Ok(())
            },
            |_status| Err(1062u32), // ERROR_SERVICE_NOT_ACTIVE
            |err| *err == 1062,
            |ctx, err| TmError::platform(ctx, format!("err={err}")),
            |states, _| {
                steps.borrow_mut().push(format!("wait:{states:?}"));
                Ok(())
            },
        );
        assert!(res.is_ok());
        assert_eq!(
            *steps.borrow(),
            vec![
                format!("wait:[{}]", scm::SERVICE_STOPPED.0),
                "start:StartServiceW(restart)".to_string(),
                format!("wait:[{}]", scm::SERVICE_RUNNING.0),
            ]
        );
    }
}
