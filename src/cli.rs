use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::ipc::DEFAULT_SESSION;

#[derive(Debug, Parser)]
#[command(
    name = "shunt",
    version,
    about = "A terminal multiplexer with a shell rail and a drawer pane",
    long_about = None,
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Option<Command>,

    #[command(flatten)]
    pub(crate) session: SessionArgs,
}

#[derive(Debug, Args)]
pub(crate) struct SessionArgs {
    /// Session to act on
    #[arg(short = 't', long = "session", global = true, value_name = "NAME", default_value = DEFAULT_SESSION)]
    pub(crate) session: String,

    /// Directory holding session sockets, overriding the default runtime location
    #[arg(long, global = true, value_name = "PATH")]
    pub(crate) socket_dir: Option<PathBuf>,

    /// Configuration file to read instead of the one under $XDG_CONFIG_HOME
    #[arg(long, global = true, value_name = "PATH")]
    pub(crate) config: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Attach to a session, starting a server if one is not already running
    Attach {
        /// Fail instead of starting a server when the session is not running
        #[arg(long)]
        no_start: bool,
    },
    /// Run the session server in the foreground
    Server,
    /// List running sessions
    #[command(visible_alias = "list-sessions")]
    Ls,
    /// Shut down a session's server, terminating its shells
    KillServer,
}

impl Cli {
    pub(crate) fn socket_dir(&self) -> Option<&PathBuf> {
        self.session.socket_dir.as_ref()
    }

    pub(crate) fn config(&self) -> Option<&PathBuf> {
        self.session.config.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn the_cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn no_subcommand_means_attach_to_the_default_session() {
        let cli = Cli::parse_from(["shunt"]);

        assert!(cli.command.is_none());
        assert_eq!(cli.session.session, DEFAULT_SESSION);
        assert!(cli.socket_dir().is_none());
        assert!(cli.config().is_none());
    }

    #[test]
    fn the_session_flag_applies_to_every_subcommand() {
        for (arguments, expected) in [
            (vec!["shunt", "-t", "work"], "work"),
            (vec!["shunt", "attach", "-t", "work"], "work"),
            (vec!["shunt", "kill-server", "--session", "work"], "work"),
            (vec!["shunt", "ls"], DEFAULT_SESSION),
        ] {
            let cli = Cli::parse_from(arguments);
            assert_eq!(cli.session.session, expected);
        }
    }

    #[test]
    fn the_config_path_can_be_overridden() {
        let cli = Cli::parse_from(["shunt", "--config", "/tmp/shunt.toml"]);

        assert_eq!(cli.config(), Some(&PathBuf::from("/tmp/shunt.toml")));
    }

    #[test]
    fn attach_can_refuse_to_start_a_server() {
        let cli = Cli::parse_from(["shunt", "attach", "--no-start"]);

        assert!(matches!(
            cli.command,
            Some(Command::Attach { no_start: true })
        ));
    }
}
