/// Line ends are CRLF, and the last line has none.
pub fn windows_line(text: &str) -> String {
    format!("{text}\r\n")
}