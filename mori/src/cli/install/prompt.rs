use std::io::{Read, Write};

#[derive(Default)]
pub(super) struct Prompt {
    answer: Option<bool>,
}

impl Prompt {
    pub(super) fn parse(&mut self, args: &[&[u8]]) {
        for arg in args {
            match *arg {
                b"-y" | b"--yes" => self.answer = Some(true),
                b"-n" | b"--no" => self.answer = Some(false),
                _ => {}
            }
        }
    }

    pub(super) fn interactive(&self) -> bool {
        self.answer.is_none()
    }

    pub(super) fn ask(
        &self,
        question: &str,
        terminal: bool,
        input: &mut impl Read,
        out: &mut impl Write,
        err: &mut impl Write,
    ) -> bool {
        if let Some(answer) = self.answer {
            let _ = writeln!(
                out,
                "{question} (y/n): {} (auto)",
                if answer { "y" } else { "n" }
            );
            return answer;
        }
        if !cfg!(windows) && !terminal {
            let _ = writeln!(
                err,
                "error: interactive prompt requires a terminal. Use -y or -n flags."
            );
            return false;
        }
        let _ = write!(out, "{question} (y/n): ");
        let _ = out.flush();
        let mut first = None;
        for _ in 0..15 {
            let mut byte = [0];
            if input.read_exact(&mut byte).is_err() {
                break;
            }
            first.get_or_insert(byte[0]);
            if byte[0] == b'\n' {
                break;
            }
        }
        matches!(first, Some(b'y' | b'Y'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_flag_wins_and_echoes_answer() {
        let mut prompt = Prompt::default();
        prompt.parse(&[b"-y", b"--no"]);
        let mut out = Vec::new();
        assert!(!prompt.ask(
            "Continue?",
            false,
            &mut &b"y\n"[..],
            &mut out,
            &mut Vec::new()
        ));
        assert_eq!(out, b"Continue? (y/n): n (auto)\n");
    }

    #[test]
    fn interactive_answer_and_eof() {
        let prompt = Prompt::default();
        for (input, expected) in
            [(b"Yes\n".as_slice(), true), (b"no\n", false), (b"", false)]
        {
            let mut out = Vec::new();
            assert_eq!(
                prompt.ask(
                    "Continue?",
                    true,
                    &mut &input[..],
                    &mut out,
                    &mut Vec::new()
                ),
                expected
            );
            assert_eq!(out, b"Continue? (y/n): ");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn non_terminal_declines() {
        let mut err = Vec::new();
        assert!(!Prompt::default().ask(
            "Continue?",
            false,
            &mut &b"y\n"[..],
            &mut Vec::new(),
            &mut err
        ));
        assert_eq!(err, b"error: interactive prompt requires a terminal. Use -y or -n flags.\n");
    }
}
