//! `-ri<P>[:<S>]`: task priority (and WinRAR's post-I/O sleep).
//!
//! WinRAR accepts a task priority from 0 (leave the default) to 15 (the
//! highest, `REALTIME_PRIORITY_CLASS`) and an optional sleep time in
//! milliseconds after read/write operations while compressing or extracting.
//! Here the priority maps onto the Windows priority classes; the sleep is
//! parsed and validated but not enforced, because the engine's I/O happens
//! inside library threads that have no such hook.

/// Parse and apply `-ri<P>[:<S>]`. Returns a message for an invalid value.
pub fn apply(spec: &str) -> Result<(), String> {
    let (priority, sleep) = match spec.split_once(':') {
        Some((priority, sleep)) => (priority, Some(sleep)),
        None => (spec, None),
    };
    let priority: u32 = priority
        .parse()
        .map_err(|_| format!("invalid -ri priority '{priority}': expected 0-15"))?;
    if priority > 15 {
        return Err(format!("invalid -ri priority '{priority}': expected 0-15"));
    }
    if let Some(sleep) = sleep {
        let sleep: u32 = sleep
            .parse()
            .map_err(|_| format!("invalid -ri sleep '{sleep}': expected 0-1000"))?;
        if sleep > 1000 {
            return Err(format!("invalid -ri sleep '{sleep}': expected 0-1000"));
        }
    }
    if priority == 0 {
        return Ok(());
    }
    set_priority(priority);
    Ok(())
}

/// 0 is handled above, 1 is the lowest and 15 the highest priority.
#[cfg(windows)]
fn set_priority(priority: u32) {
    use windows_sys::Win32::System::Threading::{
        BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, HIGH_PRIORITY_CLASS, IDLE_PRIORITY_CLASS,
        NORMAL_PRIORITY_CLASS, REALTIME_PRIORITY_CLASS, SetPriorityClass,
    };

    let class = match priority {
        1..=4 => IDLE_PRIORITY_CLASS,
        5..=8 => BELOW_NORMAL_PRIORITY_CLASS,
        9..=11 => NORMAL_PRIORITY_CLASS,
        12..=14 => HIGH_PRIORITY_CLASS,
        _ => REALTIME_PRIORITY_CLASS,
    };
    // A realtime request without the privilege fails; WinRAR stays quiet
    // about it too, so the archive operation is not aborted here.
    unsafe {
        SetPriorityClass(GetCurrentProcess(), class);
    }
}

#[cfg(not(windows))]
fn set_priority(_priority: u32) {}

#[cfg(test)]
mod tests {
    use super::apply;

    #[test]
    fn priority_specs_validate_range() {
        assert!(apply("0").is_ok());
        assert!(apply("15:1000").is_ok());
        assert!(apply("16").unwrap_err().contains("priority"));
        assert!(apply("1:1001").unwrap_err().contains("sleep"));
        assert!(apply("x").unwrap_err().contains("priority"));
    }
}
