// SPDX-License-Identifier: GPL-3.0-only

//! The command line, which doubles as the D-Bus action names.

use clap::Parser;
use serde::{Deserialize, Serialize};

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
#[command(propagate_version = true)]
pub struct Args {
    #[clap(subcommand)]
    pub subcommand: Option<LauncherTasks>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, clap::Subcommand)]
pub enum LauncherTasks {
    #[clap(about = "Toggle the launcher and switch to the alt-tab view")]
    AltTab,
    #[clap(about = "Toggle the launcher and switch to the alt-tab view")]
    ShiftAltTab,
    #[clap(about = "Start the launcher with an input")]
    Input { input: Option<String> },
    #[clap(about = "Close the launcher if open")]
    Close,
    #[clap(about = "Switch to the next window of the current application")]
    AppWindowNext,
    #[clap(about = "Switch to the previous window of the current application")]
    AppWindowPrev,
}

impl LauncherTasks {
    /// The name sent over D-Bus to a running instance.
    pub fn to_action(&self) -> Option<String> {
        serde_json::to_string(self).ok()
    }

    pub fn from_action(action: &str) -> Option<Self> {
        serde_json::from_str(action).ok()
    }
}
