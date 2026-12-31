//! `ntj-tf5-multicoder-cli mcp`: a read-only MCP server over stdio for debugging, from the settings file and the take
//! folders. It opens no port and no device, claims no driver and writes no file, so that it can run during a take.
//!
//! Nothing here may call `Settings::load`, which renames a damaged file, or `disk::look`, which may make a folder.

/// The same file as in tetherlink; not all of it is used here.
#[allow(dead_code)]
mod protocol;
mod redact;
mod take_txt;
mod tools;

use std::io;
use std::path::PathBuf;

use crate::settings::Settings;

/// Serves until the client closes stdin. Standard output carries only the protocol. `takes` are folders with takes, in
/// place of the folders in the settings.
pub fn run(takes: Vec<PathBuf>) -> io::Result<()> {
    let tools = tools::Tools { settings: Settings::path(), takes };
    protocol::serve(&tools, io::stdin().lock(), io::stdout().lock())
}
