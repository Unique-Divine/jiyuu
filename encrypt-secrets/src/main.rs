use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::ExitCode;
use std::{env, fs};

use clap::{error::ErrorKind, Parser, Subcommand};
use encrypt_secrets::{Store, MAX_SECRET_BYTES};
use rustix::fs::{fstat, renameat_with, FileType, RenameFlags, CWD};
use zeroize::Zeroizing;

#[derive(Parser)]
#[command(version, about = "Manage encrypted credentials locally")]
struct Cli {
    /// Private state directory. Defaults to encrypt-secrets under XDG_STATE_HOME.
    #[arg(long, env = "ENCRYPT_SECRETS_DIR", hide_env_values = true)]
    store: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write the decrypted entry to the calling process through stdout.
    Get { name: String },
    /// Store bytes piped from the calling process through stdin.
    Put {
        name: String,
        /// Refuse to replace an existing entry.
        #[arg(long)]
        if_absent: bool,
    },
    /// Remove one entry without exposing its contents.
    Remove { name: String },
    /// List entry names without decrypting values.
    List,
    /// Move the old standalone state directory to the new name.
    MigrateDefault,
}

fn state_home() -> Option<PathBuf> {
    env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::home_dir().map(|home| home.join(".local/state")))
}

fn exists(path: &std::path::Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn default_paths() -> Result<(PathBuf, PathBuf), &'static str> {
    let state =
        state_home().ok_or("set --store to a private state directory")?;
    Ok((
        state.join("local-secret-store"),
        state.join("encrypt-secrets"),
    ))
}

fn default_store() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let (old, new) = default_paths()?;
    match (exists(&old)?, exists(&new)?) {
        (true, true) => {
            Err("both default directories exist; select one with --store".into())
        }
        (true, false) => Ok(old),
        _ => Ok(new),
    }
}

fn migrate_default() -> Result<(), Box<dyn std::error::Error>> {
    let (old, new) = default_paths()?;
    match (exists(&old)?, exists(&new)?) {
        (true, false) => {
            // Validate ownership and permissions through the store without
            // decrypting any entries. The rename refuses a concurrent target.
            Store::new(old.clone()).names()?;
            renameat_with(CWD, &old, CWD, &new, RenameFlags::NOREPLACE)?;
            fs::File::open(new.parent().ok_or("missing state parent")?)?
                .sync_all()?;
            Ok(())
        }
        (true, true) => {
            Err("both default directories exist; no directory was moved".into())
        }
        (false, true) => Ok(()),
        (false, false) => Err("no legacy default directory found".into()),
    }
}

fn require_pipe(fd: impl AsFd) -> Result<(), &'static str> {
    let stat = fstat(fd).map_err(|_| "could not inspect the credential pipe")?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::Fifo {
        return Err("credential bytes must pass through a pipe");
    }
    Ok(())
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let explicit = cli
        .store
        .or_else(|| env::var_os("LOCAL_SECRET_STORE_DIR").map(PathBuf::from));
    if matches!(cli.command, Command::MigrateDefault) {
        if explicit.is_some() {
            return Err(
                "migrate-default requires the default state directory".into()
            );
        }
        return migrate_default();
    }
    let store = Store::new(match explicit {
        Some(path) => path,
        None => default_store()?,
    });
    match cli.command {
        Command::Get { name } => {
            let stdout = io::stdout();
            require_pipe(&stdout)?;
            let payload = store.read(&name)?;
            let mut output = stdout.lock();
            output.write_all(&payload)?;
            output.flush()?;
        }
        Command::Put { name, if_absent } => {
            let stdin = io::stdin();
            require_pipe(&stdin)?;
            let mut payload = Zeroizing::new(Vec::new());
            stdin
                .lock()
                .take((MAX_SECRET_BYTES + 1) as u64)
                .read_to_end(&mut payload)?;
            if if_absent {
                store.create(&name, &payload)?;
            } else {
                store.write(&name, &payload)?;
            }
        }
        Command::Remove { name } => {
            store.remove(&name)?;
        }
        Command::List => {
            for name in store.names()? {
                println!("{name}");
            }
        }
        Command::MigrateDefault => unreachable!(),
    }
    Ok(())
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            error.exit()
        }
        Err(_) => {
            eprintln!(
                "encrypt-secrets: invalid arguments. Run --help for usage"
            );
            return ExitCode::from(2);
        }
    };
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("encrypt-secrets: {error}");
            ExitCode::FAILURE
        }
    }
}
