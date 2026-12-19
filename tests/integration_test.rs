// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]

use systemd_sysusers::{parse_conf, render_conf, valid_name};

#[test]
fn sysusers_parse_validate_and_render_roundtrip() {
    // Arrange
    let text = "u sigmaos - \"SigmaOS Service\" /var/lib/sigmaos /usr/sbin/nologin\n";

    // Act
    let records = parse_conf(text).expect("parse sysusers");
    let rendered = render_conf(&records);

    // Assert
    assert!(valid_name("sigmaos"));
    assert!(!valid_name("bad user!"));
    assert_eq!(records.len(), 1);
    assert!(rendered.contains("sigmaos"));
}
