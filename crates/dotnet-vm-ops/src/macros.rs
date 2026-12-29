#[macro_export]
macro_rules! vm_try {
    ($expr:expr) => {
        match $expr {
            Ok(v) => v,
            Err(e) => {
                return ::dotnet_vm_data::StepResult::Error(dotnet_types::error::VmError::from(e));
            }
        }
    };
}

/// Unwraps a `Result<_, StepResult>`, returning the step result on `Err`.
#[macro_export]
macro_rules! step_try {
    ($expr:expr) => {
        match $expr {
            Ok(v) => v,
            Err(step) => return step,
        }
    };
}
