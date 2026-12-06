//! Open at login on Windows: a value under the current user's Run key,
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, that starts this program. Task Manager's
//! Startup apps page can turn such an entry off without removing it, by a value of the same name
//! under `...\Explorer\StartupApproved\Run`, so the switch reads both. The app reads them each
//! time the settings show, since a person can change either elsewhere. Nothing here touches the
//! registry.

use crate::network::same_program;

/// The value's name under both keys: the product's name, which neither language translates.
pub const VALUE: &str = "Mac2Windows";

/// The Run value for `program`: its path in quotes, so a path with spaces stays one.
pub fn command(program: &str) -> String {
    format!("\"{program}\"")
}

/// The program a Run value starts: the quoted part, or for an unquoted one everything up to the
/// end of the first `.exe`, else up to the first space.
pub fn program(command: &str) -> &str {
    let command = command.trim();
    if let Some(rest) = command.strip_prefix('"') {
        return rest.split('"').next().unwrap_or("");
    }
    let lower = command.to_ascii_lowercase();
    if let Some(end) = lower.find(".exe") {
        return &command[..end + 4];
    }
    command.split_whitespace().next().unwrap_or("")
}

/// Whether Task Manager leaves the entry on. Its `StartupApproved` value starts with a byte whose
/// low bit is set when the entry is turned off (2 on, 3 off). No value means on.
pub fn approved(data: Option<&[u8]>) -> bool {
    data.and_then(|data| data.first()).is_none_or(|first| first & 1 == 0)
}

/// The switch: on when the Run value starts this very program and Task Manager leaves it on. A
/// value for a copy elsewhere, as after the exe moved, reads as off, and turning it on writes
/// this one.
pub fn opens_at_login(run: Option<&str>, approval: Option<&[u8]>, this: &str) -> bool {
    run.is_some_and(|run| same_program(program(run), this)) && approved(approval)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Program Files\Mac2Windows\m2w-windows.exe";

    #[test]
    fn the_command_quotes_the_path() {
        assert_eq!(command(EXE), format!("\"{EXE}\""));
        assert_eq!(program(&command(EXE)), EXE);
    }

    #[test]
    fn a_command_names_its_program() {
        assert_eq!(program(r#""C:\A B\x.exe" --flag"#), r"C:\A B\x.exe");
        assert_eq!(program(r"C:\A B\x.exe --flag"), r"C:\A B\x.exe");
        assert_eq!(program(r"C:\A B\X.EXE"), r"C:\A B\X.EXE");
        assert_eq!(program(r"C:\tool --flag"), r"C:\tool");
        assert_eq!(program("  "), "");
        assert_eq!(program("\""), "");
    }

    #[test]
    fn task_manager_can_turn_it_off() {
        assert!(approved(None));
        assert!(approved(Some(&[])));
        assert!(approved(Some(&[2, 0, 0, 0])));
        assert!(approved(Some(&[6, 0])));
        assert!(!approved(Some(&[3, 0, 0, 0, 0x10, 0x20])));
        assert!(!approved(Some(&[7])));
    }

    #[test]
    fn the_switch_follows_both_values() {
        let run = command(EXE);
        assert!(opens_at_login(Some(&run), None, EXE));
        assert!(opens_at_login(Some(&run.to_lowercase()), Some(&[2]), EXE));
        assert!(!opens_at_login(Some(&run), Some(&[3]), EXE));
        assert!(!opens_at_login(None, None, EXE));
        assert!(!opens_at_login(Some(r#""C:\Old\m2w-windows.exe""#), None, EXE));
        assert!(!opens_at_login(Some(""), None, EXE));
    }
}
