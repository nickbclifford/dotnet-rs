//! The process as guest code sees it through `System.Environment`: its variables, its exit code
//! and whether it is ending.
use dotnet_utils::sync::{AtomicI32, Mutex, Ordering};
use dotnet_vm_data::ManagedException;
use std::collections::BTreeMap;

/// How a process that guest code ended reports itself.
#[derive(Clone)]
pub(crate) enum ProcessEnd {
    /// `Environment.Exit` ran to completion; the status is the exit code.
    Exited,
    /// A `ProcessExit` handler threw.
    Threw(ManagedException),
}

enum Exit {
    NotRequested,
    /// One thread is running the `ProcessExit` handlers.
    RaisingEvents,
    Ended(ProcessEnd),
}

pub(crate) struct Process {
    /// A copy of the host's variables. As on CoreCLR, native code in the process does not see
    /// what the guest sets.
    environment: Mutex<BTreeMap<String, String>>,
    exit_code: AtomicI32,
    exit: Mutex<Exit>,
}

/// Names and values end at their first NUL.
fn until_nul(text: &str) -> &str {
    text.split_once('\0').map_or(text, |(head, _)| head)
}

impl Process {
    pub(crate) fn from_host() -> Self {
        let environment = std::env::vars_os()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.to_string_lossy().into_owned(),
                )
            })
            .collect();
        Self {
            environment: Mutex::new(environment),
            exit_code: AtomicI32::new(0),
            exit: Mutex::new(Exit::NotRequested),
        }
    }

    pub(crate) fn variable(&self, name: &str) -> Option<String> {
        self.environment.lock().get(until_nul(name)).cloned()
    }

    /// Sets a variable, or removes it when `value` is absent.
    pub(crate) fn set_variable(&self, name: &str, value: Option<&str>) {
        let name = until_nul(name);
        let mut environment = self.environment.lock();
        match value {
            Some(value) => {
                environment.insert(name.to_owned(), until_nul(value).to_owned());
            }
            None => {
                environment.remove(name);
            }
        }
    }

    /// Every variable as `name=value\0`. Like CoreLib, this leaves out a name that is empty or
    /// starts with `=`, which only the host can have made.
    pub(crate) fn environment_block(&self) -> String {
        let environment = self.environment.lock();
        let mut block = String::new();
        for (name, value) in environment.iter() {
            if name.is_empty() || name.starts_with('=') {
                continue;
            }
            block.push_str(name);
            block.push('=');
            block.push_str(value);
            block.push('\0');
        }
        block
    }

    pub(crate) fn exit_code(&self) -> i32 {
        self.exit_code.load(Ordering::Acquire)
    }

    pub(crate) fn set_exit_code(&self, code: i32) {
        self.exit_code.store(code, Ordering::Release);
    }

    /// Claims the exit for the caller, who then raises the events. Only the first claim succeeds.
    pub(crate) fn begin_exit(&self, code: i32) -> bool {
        let mut exit = self.exit.lock();
        if !matches!(*exit, Exit::NotRequested) {
            return false;
        }
        self.set_exit_code(code);
        *exit = Exit::RaisingEvents;
        true
    }

    pub(crate) fn end(&self, end: ProcessEnd) {
        *self.exit.lock() = Exit::Ended(end);
    }

    pub(crate) fn ended(&self) -> Option<ProcessEnd> {
        match &*self.exit.lock() {
            Exit::Ended(end) => Some(end.clone()),
            Exit::NotRequested | Exit::RaisingEvents => None,
        }
    }
}
