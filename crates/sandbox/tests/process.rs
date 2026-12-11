//! Starting a program that was written a moment ago.

use std::io::Write;
use std::time::Duration;

use quarry_core::{CliConfig, CliFormat};
use quarry_sandbox::process::run;

/// A script still open for writing when it is started.
///
/// Linux refuses to exec a file that any process holds open for writing
/// (`ETXTBSY`, "Text file busy"). Tests that write a probe script and run
/// it at once hit this when another test's child is between `fork` and
/// `exec`, because that child inherited the writer's descriptor: in CI it
/// failed `a_query_cannot_make_the_hook_run_a_command` and
/// `a_command_that_will_not_stop_printing_cannot_take_the_server_with_it`
/// on runs that changed neither. Holding the descriptor open for 40 ms
/// makes that window certain instead of rare, and the start has to wait it
/// out. macOS does not refuse the exec, so there this passes either way.
#[test]
fn a_script_still_open_for_writing_is_started_once_it_is_closed() {
    let dir = std::env::temp_dir().join(format!("quarry-busy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("probe.sh");
    let mut file = std::fs::File::create(&path).expect("create");
    file.write_all(b"#!/bin/sh\ncat > /dev/null\necho started\n")
        .expect("write");
    file.flush().expect("flush");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    let closer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        drop(file);
    });

    let cli = CliConfig {
        command: path.to_string_lossy().into_owned(),
        args: Vec::new(),
        format: CliFormat::Text,
        env: vec!["PATH".into()],
        workdir: None,
        max_output_bytes: 1024,
        local: true,
        docker: None,
    };
    let done = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(run(&cli, &[], "hello", Duration::from_secs(5)))
        .expect("started after the writer closed");
    closer.join().expect("closer");

    assert!(done.success, "exit {:?}: {}", done.code, done.stderr);
    assert_eq!(done.stdout.trim(), "started");
    let _ = std::fs::remove_dir_all(&dir);
}
