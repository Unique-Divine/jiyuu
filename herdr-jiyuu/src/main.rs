mod app;
mod picker;
mod plugin;
mod tabs;

use std::path::PathBuf;
use std::process::ExitCode;

use app::{
    arrange, notify_failure, pick_agent, pick_pane, resolve_target, CliTarget,
    Direction, HerdrError,
};
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "herdr-jiyuu",
    version,
    about = "Vim-style tab and pane editing, quick pickers, and layouts for Herdr"
)]
struct Cli {
    /// Override HERDR_SOCKET_PATH (primarily for development and tests).
    #[arg(long, global = true)]
    socket_path: Option<PathBuf>,
    /// Override Herdr's current tab ID.
    #[arg(long, global = true)]
    tab_id: Option<String>,
    /// Override Herdr's current pane ID.
    #[arg(long, global = true)]
    pane_id: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Register the installed binary or open a plugin popup.
    Plugin {
        #[command(subcommand)]
        command: plugin::PluginCommand,
    },
    Layout {
        #[command(subcommand)]
        layout: Layout,
    },
    /// Search or navigate panes in the active tab, with digit shortcuts.
    FocusPane,
    /// Search or navigate live agents in the session, with digit shortcuts.
    FocusAgent,
    /// Edit the active workspace's tab order in Neovim.
    EditTabs,
    #[command(hide = true)]
    TabOrder {
        #[arg(long)]
        apply: bool,
    },
    #[command(hide = true)]
    PaneStatus { panes: Vec<String> },
}

#[derive(Debug, Subcommand)]
enum Layout {
    EvenVertical,
    EvenHorizontal,
}

impl From<Layout> for Direction {
    fn from(value: Layout) -> Self {
        match value {
            Layout::EvenVertical => Self::Down,
            Layout::EvenHorizontal => Self::Right,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Command::Plugin { command } = &cli.command {
        return match plugin::run(
            command,
            CliTarget {
                socket_path: cli.socket_path,
                tab_id: cli.tab_id,
                pane_id: cli.pane_id,
            },
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("herdr-jiyuu: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let target = match resolve_target(CliTarget {
        socket_path: cli.socket_path,
        tab_id: cli.tab_id,
        pane_id: cli.pane_id,
    }) {
        Ok(target) => target,
        Err(error) => return fail(None, error),
    };
    let result = match cli.command {
        Command::Plugin { .. } => unreachable!(),
        Command::Layout { layout } => arrange(&target, layout.into()),
        Command::FocusPane => pick_pane(&target),
        Command::FocusAgent => pick_agent(&target),
        Command::EditTabs => tabs::edit(&target),
        Command::TabOrder { apply } => {
            return match tabs::tab_order(&target, apply) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(None, error),
            };
        }
        Command::PaneStatus { panes } => {
            return match tabs::pane_status(&target, &panes) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => fail(None, error),
            };
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(Some(&target), error),
    }
}

fn fail(target: Option<&app::Target>, error: HerdrError) -> ExitCode {
    if let Some(target) = target {
        notify_failure(target, &error);
    }
    eprintln!("herdr-jiyuu: {error}");
    ExitCode::FAILURE
}
