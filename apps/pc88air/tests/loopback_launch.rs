use std::ffi::OsString;

use pc88air::cli::{CliError, parse_desktop};

#[test]
fn launcher_enables_local_mcp_only_with_the_explicit_switch() {
    assert!(!parse_desktop(&[]).unwrap().mcp_listen);
    let explicit = ["--mcp-listen", "-4mhz", "-romboot"].map(OsString::from);
    assert!(parse_desktop(&explicit).unwrap().mcp_listen);
}

#[test]
fn launcher_listens_on_the_default_port_unless_one_is_given() {
    assert_eq!(parse_desktop(&[]).unwrap().mcp_port, None);
}

#[test]
fn mcp_port_selects_the_port_and_enables_local_mcp() {
    let options = parse_desktop(&["--mcp-port", "18802"].map(OsString::from)).unwrap();
    assert_eq!((options.mcp_listen, options.mcp_port), (true, Some(18802)));
}

#[test]
fn mcp_port_rejects_missing_zero_and_out_of_range_values() {
    for arguments in [
        &["--mcp-port"][..],
        &["--mcp-port", "0"],
        &["--mcp-port", "65536"],
        &["--mcp-port", "http"],
        &["--mcp-port", "-4mhz"],
    ] {
        let arguments: Vec<_> = arguments.iter().map(OsString::from).collect();
        assert!(
            matches!(parse_desktop(&arguments), Err(CliError::InvalidPort(_))),
            "{arguments:?}"
        );
    }
}

#[test]
fn volume_option_sets_the_level_for_this_run_only() {
    assert_eq!(parse_desktop(&[]).unwrap().volume, None);
    let options = parse_desktop(&["--volume", "0"].map(OsString::from)).unwrap();
    assert_eq!(options.volume.map(pc88_app::Volume::percent), Some(0));
}

#[test]
fn volume_option_takes_its_value_before_disk_image_numbers() {
    let options = parse_desktop(&["game.d88", "--volume", "50"].map(OsString::from)).unwrap();
    assert_eq!(options.volume.map(pc88_app::Volume::percent), Some(50));
}

#[test]
fn volume_option_rejects_missing_and_out_of_range_values() {
    for arguments in [
        &["--volume"][..],
        &["--volume", "101"],
        &["--volume", "-1"],
        &["--volume", "80%"],
        &["--volume", "-4mhz"],
    ] {
        let arguments: Vec<_> = arguments.iter().map(OsString::from).collect();
        assert!(
            matches!(parse_desktop(&arguments), Err(CliError::InvalidVolume(_))),
            "{arguments:?}"
        );
    }
}
