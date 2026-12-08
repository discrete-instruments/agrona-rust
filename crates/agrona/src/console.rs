use std::io::{self, BufRead, Write};

/// Interactive console prompt barrier matching `org.agrona.console.ContinueBarrier`.
#[derive(Debug, Clone)]
pub struct ContinueBarrier {
    label: String,
}

impl ContinueBarrier {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
        }
    }

    #[inline]
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn await_response(&self) -> io::Result<bool> {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut reader = stdin.lock();
        let mut writer = stdout.lock();
        self.await_with(&mut reader, &mut writer)
    }

    pub fn await_with<R: BufRead, W: Write>(
        &self,
        reader: &mut R,
        writer: &mut W,
    ) -> io::Result<bool> {
        write!(writer, "\n{} (y/n): ", self.label)?;
        writer.flush()?;
        let mut line = String::new();
        reader.read_line(&mut line)?;
        Ok(line.trim().eq_ignore_ascii_case("y"))
    }
}
