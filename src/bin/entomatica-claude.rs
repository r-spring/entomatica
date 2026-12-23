//! The program an editor's Claude Code extension runs in place of `claude`. See `src/wrap.rs`.
fn main() -> std::process::ExitCode {
    entomatica::wrap::claude()
}
