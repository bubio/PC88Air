use std::io::{self, BufRead, Write};

use pc88_app::storage::{MediaStorage, RomStorage};

use crate::Handler;

/// Serves newline-delimited requests until EOF.
pub fn serve(
    handler: &mut Handler<'_, impl MediaStorage + RomStorage>,
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? != 0 {
        if !line.iter().all(u8::is_ascii_whitespace)
            && let Some(response) = handler.handle(&line)
        {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
        line.clear();
    }
    Ok(())
}
