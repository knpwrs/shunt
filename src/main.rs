#[cfg(target_os = "ios")]
compile_error!("Shunt does not support iOS");

mod agent_icons;
mod app;
mod cli;
mod client;
mod config;
mod cwd;
mod icons;
mod input;
mod ipc;
mod keys;
mod nerd_font;
mod notifications;
mod picker;
mod process;
mod protocol;
mod runtime;
mod server;
mod session;
mod ui;

use std::{io, path::PathBuf, process::ExitCode};

use clap::Parser;

use cli::{Cli, Command};

fn main() -> ExitCode {
    let cli = Cli::parse();
    match dispatch(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("shunt: {error}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(cli: &Cli) -> io::Result<()> {
    let session = cli.session.session.as_str();
    let socket_directory = cli.socket_dir();
    let config_path = cli.config();

    match cli.command {
        None => client::attach(session, socket_directory, config_path, true),
        Some(Command::Attach { no_start }) => {
            client::attach(session, socket_directory, config_path, !no_start)
        }
        Some(Command::Server) => server::run(session, socket_directory, config_path),
        Some(Command::Ls) => list_sessions(socket_directory),
        Some(Command::KillServer) => kill_server(session, socket_directory),
    }
}

fn list_sessions(socket_directory: Option<&PathBuf>) -> io::Result<()> {
    let sessions = ipc::list_sessions(socket_directory)?;
    if sessions.is_empty() {
        println!("no running sessions");
        return Ok(());
    }
    for session in sessions {
        println!("{session}");
    }
    Ok(())
}

fn kill_server(session: &str, socket_directory: Option<&PathBuf>) -> io::Result<()> {
    let stream = ipc::connect(session, socket_directory).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("no server is running for session '{session}'"),
        )
    })?;
    protocol::write_message(&mut &stream, &protocol::ClientMessage::Shutdown)?;
    // The server acknowledges before it stops, so waiting for the reply confirms the request landed
    // instead of racing the socket closing.
    let _ = protocol::read_message::<protocol::ServerMessage>(&mut &stream);
    println!("killed session '{session}'");
    Ok(())
}
