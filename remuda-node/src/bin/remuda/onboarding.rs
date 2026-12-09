use remuda::workspace::onboarding::{self, LocalNode};
use remuda_core::protocol::Response;
use std::{
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

pub(super) fn open(server: &str, socket: &Path) -> ExitCode {
    let cli = std::env::current_exe().ok();
    let node = onboarding::local_node(socket, cli.as_deref());
    if let LocalNode::Running(build) = node {
        let reply = build.map_or(Response::Ok, Response::Value);
        return super::workspace_tui::open_local(server, socket, super::skew_notice(Ok(reply)));
    }

    println!("Remuda {} · {server}", remuda::dist::BUILD_VERSION);
    println!("Local daemon: {}", node.description());
    println!("  1. Use this device\n  2. Connect to another device");
    match prompt("Choose 1 or 2 (Enter to close): ") {
        Ok(choice) if choice == "1" => {
            match node {
                LocalNode::Stopped => println!("Next: remuda -s {server} daemon start"),
                LocalNode::Missing => println!("Next: remuda -s {server} daemon install"),
                _ => println!("Next: remuda -s {server} doctor"),
            }
            ExitCode::SUCCESS
        }
        Ok(choice) if choice == "2" => match prompt("SSH host or alias: ") {
            Ok(host) if remuda_client::ssh::valid_ssh_destination(&host) => {
                super::workspace_tui::open_ssh(&host)
            }
            Ok(_) => super::fail("Enter a valid SSH hostname, address, or alias."),
            Err(error) => super::fail(error),
        },
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => super::fail(error),
    }
}

fn prompt(label: &str) -> io::Result<String> {
    print!("{label}");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}
