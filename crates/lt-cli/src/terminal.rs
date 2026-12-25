//! The real terminal: stdout/stderr, hidden prompts, `$EDITOR`, Ctrl+C.

use std::future::Future;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;
use std::pin::Pin;
use std::process::Command;

use crate::Console;

pub struct Terminal;

/// Used without `VISUAL` and `EDITOR`.
const DEFAULT_EDITOR: &str = if cfg!(windows) { "notepad.exe" } else { "vi" };

fn editor(var: impl Fn(&str) -> Option<String>) -> String {
    var("VISUAL")
        .or_else(|| var("EDITOR"))
        .unwrap_or_else(|| DEFAULT_EDITOR.to_owned())
}

impl Console for Terminal {
    fn out(&mut self, text: &str) {
        println!("{text}");
    }

    fn err(&mut self, text: &str) {
        eprintln!("{text}");
    }

    fn secret(&mut self, prompt: &str) -> io::Result<String> {
        if io::stdin().is_terminal() {
            rpassword::prompt_password(prompt)
        } else {
            let mut line = String::new();
            if io::stdin().lock().read_line(&mut line)? == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "end of input"));
            }
            Ok(line)
        }
    }

    fn line(&mut self, prompt: &str) -> io::Result<String> {
        eprint!("{prompt}");
        io::stderr().flush()?;
        let mut line = String::new();
        if io::stdin().lock().read_line(&mut line)? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "end of input"));
        }
        Ok(line)
    }

    fn interactive(&self) -> bool {
        io::stdin().is_terminal()
    }

    fn ask(&mut self, question: &str) -> io::Result<bool> {
        eprint!("{question} [y/N] ");
        io::stderr().flush()?;
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line)?;
        Ok(matches!(line.trim(), "y" | "Y" | "yes"))
    }

    fn edit(&mut self, path: &Path) -> io::Result<()> {
        let editor = editor(|name| std::env::var(name).ok());
        // The editor variable may carry arguments, e.g. `code --wait`.
        let mut words = editor.split_whitespace();
        let program = words.next().unwrap_or(DEFAULT_EDITOR);
        let status = Command::new(program).args(words).arg(path).status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("{program} exited with {status}")))
        }
    }

    fn interrupted(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {
            if tokio::signal::ctrl_c().await.is_err() {
                // Without a signal handler, only the run's own end stops it.
                std::future::pending::<()>().await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_editor_of_the_user_wins_over_the_one_of_the_system() {
        let set = |names: &'static [&'static str]| {
            move |name: &str| names.contains(&name).then(|| format!("my-{name}"))
        };
        assert_eq!(editor(set(&["VISUAL", "EDITOR"])), "my-VISUAL");
        assert_eq!(editor(set(&["EDITOR"])), "my-EDITOR");
        #[cfg(windows)]
        assert_eq!(editor(set(&[])), "notepad.exe");
        #[cfg(not(windows))]
        assert_eq!(editor(set(&[])), "vi");
    }
}
