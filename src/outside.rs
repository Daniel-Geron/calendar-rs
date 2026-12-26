//! What reaches outside this app's window: the browser, a mail app, folders, file dialogs, other
//! copies of this program. Tests never do any of that; they note what would have happened.

/// Opens a link, or a folder, with the app Windows has for it. (Links from other people first go
/// through [`crate::model::open_web`].)
pub fn open(what: &str) -> bool {
    #[cfg(test)]
    return crate::nettest::browse(what) || note(what);
    #[cfg(not(test))]
    open::that_detached(what).is_ok()
}

/// Starts another copy of this program.
pub fn start_self(args: &[&str]) {
    #[cfg(test)]
    note(&format!("start {args:?}"));
    #[cfg(not(test))]
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).args(args).spawn();
    }
}

#[cfg(test)]
thread_local! {
    pub static NOTED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(vec![]) };
}

#[cfg(test)]
pub fn note(what: &str) -> bool {
    NOTED.with_borrow_mut(|v| v.push(what.into()));
    true
}

/// What was noted since the last time.
#[cfg(test)]
pub fn noted() -> Vec<String> {
    NOTED.take()
}
