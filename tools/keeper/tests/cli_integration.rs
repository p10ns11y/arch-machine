//! Dual CLI runs: simple any-2-of-3 + escrow get without passphrase.

use std::fs;
use std::process::Command;
use tempfile::tempdir;

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_keeper"));
    c.env_remove("KEEPER_PASSPHRASE");
    c.env_remove("KEEPER_KNOWLEDGE");
    c
}

#[test]
fn dual_cli_simple_recover_and_escrow_get() {
    for i in 1..=2 {
        let dir = tempdir().unwrap();
        let root = dir.path().join(format!("vault{i}"));
        let escrow = dir.path().join(format!("escrow{i}.json"));
        let pass = format!("cli-pass-phrase-{i}-xx");

        let out = bin()
            .env("KEEPER_PASSPHRASE", &pass)
            .args([
                "init",
                "--escrow",
                escrow.to_str().unwrap(),
                "--root",
                root.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "init: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let init_body = String::from_utf8_lossy(&out.stdout);
        assert!(init_body.contains("ML-KEM-768"));
        assert!(init_body.contains("any-2-of-3"));

        let st = bin()
            .args(["status", "--root", root.to_str().unwrap()])
            .output()
            .unwrap();
        assert_eq!(st.status.code(), Some(2));
        let st_body = String::from_utf8_lossy(&st.stdout);
        assert!(st_body.contains("remember") || st_body.contains("ONE passphrase"));

        let put = bin()
            .env("KEEPER_PASSPHRASE", &pass)
            .args([
                "put",
                "demo",
                "--value",
                "payload-mfa",
                "--root",
                root.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(put.status.success(), "{}", String::from_utf8_lossy(&put.stderr));

        // Daily get: passphrase only (no knowledge)
        let get = bin()
            .env("KEEPER_PASSPHRASE", &pass)
            .args(["get", "demo", "--root", root.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(get.status.success(), "{}", String::from_utf8_lossy(&get.stderr));
        assert_eq!(String::from_utf8_lossy(&get.stdout).trim(), "payload-mfa");

        // Get without passphrase via escrow
        let get_esc = bin()
            .env_remove("KEEPER_PASSPHRASE")
            .args([
                "get",
                "demo",
                "--escrow",
                escrow.to_str().unwrap(),
                "--root",
                root.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            get_esc.status.success(),
            "escrow get: {}",
            String::from_utf8_lossy(&get_esc.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&get_esc.stdout).trim(),
            "payload-mfa"
        );

        // recover marks healthy
        let rec = bin()
            .env_remove("KEEPER_PASSPHRASE")
            .args([
                "recover",
                "--escrow",
                escrow.to_str().unwrap(),
                "--root",
                root.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            rec.status.success(),
            "recover: {}",
            String::from_utf8_lossy(&rec.stderr)
        );
        let body = String::from_utf8_lossy(&rec.stdout);
        assert!(body.contains("offline+device"));
        assert!(body.contains("\"healthy\": true") || body.contains("\"healthy\":true"));

        let st2 = bin()
            .args(["status", "--root", root.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(st2.status.success());
        assert!(String::from_utf8_lossy(&st2.stdout).contains("drill-proven"));
    }
}

#[test]
fn cli_enroll_yubi_mock_strong_get_and_solo_fail() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-y");
    let escrow = dir.path().join("escrow-y.json");
    let pass = "cli-yubi-pass-phrase-xx";
    let mock = "cli-mock-yubi-hmac-seed";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));

    // Enroll before secrets so mock path is clean; then put + strong get (CI allow flag)
    let en = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .env("KEEPER_YUBI_MOCK_SECRET", mock)
        .args([
            "enroll-yubikey",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        en.status.success(),
        "enroll: {}",
        String::from_utf8_lossy(&en.stderr)
    );
    let en_body = String::from_utf8_lossy(&en.stdout);
    assert!(en_body.contains("yubikey"));
    assert!(en_body.contains("any-2-of-4") || en_body.contains("\"n\": 4") || en_body.contains("\"n\":4"));

    let put = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "put",
            "api",
            "--value",
            "token-from-yubi-path",
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(put.status.success(), "{}", String::from_utf8_lossy(&put.stderr));

    // Strong get with mock after secrets requires explicit CI allow
    let get = bin()
        .env_remove("KEEPER_PASSPHRASE")
        .env("KEEPER_YUBI_MOCK_SECRET", mock)
        .env("KEEPER_ALLOW_YUBI_MOCK", "1")
        .args(["get", "api", "--yubi", "--root", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(get.status.success(), "get --yubi: {}", String::from_utf8_lossy(&get.stderr));
    assert_eq!(
        String::from_utf8_lossy(&get.stdout).trim(),
        "token-from-yubi-path"
    );

    // Solo yubi must fail
    let probe = bin()
        .env("KEEPER_YUBI_MOCK_SECRET", mock)
        .args(["yubi-probe", "--root", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        probe.status.success(),
        "yubi-probe should succeed when solo rejected: {}",
        String::from_utf8_lossy(&probe.stderr)
    );
    assert!(String::from_utf8_lossy(&probe.stdout).contains("soloYubiRejected"));

    // After enroll, status must not stay falsely healthy
    let st = bin()
        .args(["status", "--root", root.to_str().unwrap()])
        .output()
        .unwrap();
    let st_body = String::from_utf8_lossy(&st.stdout);
    assert!(
        st_body.contains("any-2-of-4-strong-yubi"),
        "status model: {st_body}"
    );
    assert!(
        st_body.contains("\"drillProven\": false") || st_body.contains("\"drillProven\":false"),
        "enroll must clear drill: {st_body}"
    );
}

#[test]
fn cli_loop_script_onboard_healthy_no_env_passphrase() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-onboard");
    let escrow = dir.path().join("escrow-onboard.json");
    let script = dir.path().join("onboard.json");
    // lines: secret name only; secrets: pass, confirm, secret value
    // No KEEPER_PASSPHRASE in env — all via scripted secret prompts
    std::fs::write(
        &script,
        r#"{
          "practice": true,
          "lines": ["demo"],
          "secrets": ["script-pass-xx", "script-pass-xx", "demo-from-script"]
        }"#,
    )
    .unwrap();

    let out = bin()
        .env_remove("KEEPER_PASSPHRASE")
        .env_remove("KEEPER_PASSPHRASE_FILE")
        .args([
            "loop",
            "--practice",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
            "--script",
            script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "loop script: stderr={} stdout={}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let body = String::from_utf8_lossy(&out.stdout);
    assert!(
        body.contains("\"healthy\": true") || body.contains("\"healthy\":true"),
        "expected healthy: {body}"
    );
    assert!(body.contains("demo"));
    // Secret material must not appear as argv (we never passed it) — and not as a bare CLI arg
    let cmdline_like = format!("{:?}", out);
    assert!(!cmdline_like.contains("--value"));

    let get = bin()
        .env("KEEPER_PASSPHRASE", "script-pass-xx")
        .args(["get", "demo", "--root", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(get.status.success(), "{}", String::from_utf8_lossy(&get.stderr));
    assert_eq!(
        String::from_utf8_lossy(&get.stdout).trim(),
        "demo-from-script"
    );
}

#[test]
fn cli_rebind_rewrites_device_binding() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-rebind");
    let escrow = dir.path().join("escrow-rebind.json");
    let pass = "cli-rebind-pass-xx";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));

    let secret_file = dir.path().join("secret.txt");
    std::fs::write(&secret_file, "rebind-payload").unwrap();
    let put = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "put",
            "demo",
            "--file",
            secret_file.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(put.status.success(), "{}", String::from_utf8_lossy(&put.stderr));

    let device_before = std::fs::read_to_string(root.join("shares/device.sealed.json")).unwrap();

    let rb = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "rebind",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        rb.status.success(),
        "rebind: {}",
        String::from_utf8_lossy(&rb.stderr)
    );
    let rb_body = String::from_utf8_lossy(&rb.stdout);
    assert!(rb_body.contains("reseal-device") || rb_body.contains("\"ok\": true"));
    assert!(
        rb_body.contains("\"drillProven\": false") || rb_body.contains("\"drillProven\":false")
    );

    let device_after = std::fs::read_to_string(root.join("shares/device.sealed.json")).unwrap();
    assert_ne!(
        device_before, device_after,
        "device blob must change after rebind"
    );

    // Daily get still works on this machine (rebind to live fingerprint)
    let get = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args(["get", "demo", "--root", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(get.status.success(), "{}", String::from_utf8_lossy(&get.stderr));
    assert_eq!(
        String::from_utf8_lossy(&get.stdout).trim(),
        "rebind-payload"
    );

    // Recover drill required again
    let st = bin()
        .args(["status", "--root", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(st.status.code(), Some(2));
}

#[test]
fn cli_put_escrow_no_passphrase() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-put-escrow");
    let escrow = dir.path().join("escrow-put.json");
    let pass = "cli-put-escrow-pass-xx";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );

    let secret_file = dir.path().join("secret.txt");
    std::fs::write(&secret_file, "escrow-put-payload").unwrap();
    let put = bin()
        .env_remove("KEEPER_PASSPHRASE")
        .args([
            "put-escrow",
            "demo",
            "--file",
            secret_file.to_str().unwrap(),
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        put.status.success(),
        "put-escrow: {}",
        String::from_utf8_lossy(&put.stderr)
    );

    let put_flag_rejected = bin()
        .env_remove("KEEPER_PASSPHRASE")
        .args([
            "put",
            "demo",
            "--file",
            secret_file.to_str().unwrap(),
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !put_flag_rejected.status.success(),
        "put --escrow must not be a flag on daily put"
    );

    let get_esc = bin()
        .env_remove("KEEPER_PASSPHRASE")
        .args([
            "get",
            "demo",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        get_esc.status.success(),
        "get --escrow: {}",
        String::from_utf8_lossy(&get_esc.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&get_esc.stdout).trim(),
        "escrow-put-payload"
    );

    let get = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args(["get", "demo", "--root", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        get.status.success(),
        "{}",
        String::from_utf8_lossy(&get.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&get.stdout).trim(),
        "escrow-put-payload"
    );
}

#[test]
fn cli_put_escrow_missing_escrow_fails_before_secret() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-missing-escrow");
    let escrow = dir.path().join("escrow-real.json");
    let missing = dir.path().join("missing-escrow.json");
    let pass = "cli-missing-escrow-pass-xx";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));

    let secret_file = dir.path().join("secret.txt");
    std::fs::write(&secret_file, "never-read").unwrap();
    let put = bin()
        .env_remove("KEEPER_PASSPHRASE")
        .args([
            "put-escrow",
            "demo",
            "--file",
            secret_file.to_str().unwrap(),
            "--escrow",
            missing.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!put.status.success());
    let err = String::from_utf8_lossy(&put.stderr);
    assert!(
        err.contains(&format!("escrow file not found: {}", missing.display())),
        "stderr: {err}"
    );
}

fn pending_path(root: &std::path::Path) -> std::path::PathBuf {
    root.join("escrow-PENDING-copy-to-usb.json")
}

fn status_json(root: &std::path::Path) -> (std::process::Output, serde_json::Value) {
    let st = bin()
        .args(["status", "--root", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        !st.stdout.is_empty(),
        "status stdout: {}",
        String::from_utf8_lossy(&st.stderr)
    );
    let body: serde_json::Value = serde_json::from_slice(&st.stdout).expect("status json");
    (st, body)
}

#[test]
fn init_distinct_escrow_does_not_write_vault_pending() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-pending");
    let escrow = dir.path().join("external-escrow.json");
    let pending = pending_path(&root);
    let pass = "pending-mirror-pass-xx";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    assert!(escrow.is_file(), "primary escrow should exist");
    assert!(
        !pending.exists(),
        "distinct --escrow must not create vault-root PENDING"
    );

    let (st, body) = status_json(&root);
    assert_eq!(
        body["escrowDefaultPath"].as_str().unwrap(),
        pending.to_str().unwrap()
    );
    assert_eq!(body["escrowDefaultExists"].as_bool(), Some(false));
    assert!(body.get("warnings").is_none());
    let stderr = String::from_utf8_lossy(&st.stderr);
    assert!(
        !stderr.contains("co-locates the offline share"),
        "status must stay quiet when PENDING is absent: {stderr}"
    );

    let rec = bin()
        .args([
            "recover",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        rec.status.success(),
        "recover: {}",
        String::from_utf8_lossy(&rec.stderr)
    );
}

#[test]
fn init_default_pending_path_still_writes_staging_file() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-default-pending");
    fs::create_dir_all(&root).unwrap();
    let pending = pending_path(&root);
    let dotted = root.join(".").join("escrow-PENDING-copy-to-usb.json");
    let pass = "default-pending-pass-xx";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            dotted.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    assert!(
        pending.is_file(),
        "default staging path must still be written"
    );

    let (st, body) = status_json(&root);
    assert_eq!(body["escrowDefaultExists"].as_bool(), Some(true));
    let warnings = body["warnings"].as_array().expect("warnings array");
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0]
        .as_str()
        .unwrap()
        .contains("co-locates the offline share"));
    let stderr = String::from_utf8_lossy(&st.stderr);
    assert!(
        stderr.contains("co-locates the offline share"),
        "human-readable status warning missing: {stderr}"
    );
}

#[test]
fn loop_without_escrow_writes_default_pending_path() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-loop-pending");
    let pending = pending_path(&root);
    let script = dir.path().join("onboard-pending.json");
    fs::write(
        &script,
        r#"{
          "practice": false,
          "lines": ["loop-secret"],
          "secrets": ["loop-pass-xx", "loop-pass-xx", "loop-payload"]
        }"#,
    )
    .unwrap();

    let out = bin()
        .env_remove("KEEPER_PASSPHRASE")
        .env_remove("KEEPER_PASSPHRASE_FILE")
        .args([
            "loop",
            "--root",
            root.to_str().unwrap(),
            "--script",
            script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "loop default pending: stderr={} stdout={}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        pending.is_file(),
        "loop without --escrow must write the default PENDING path"
    );
}

#[test]
fn resplit_and_rebind_distinct_escrow_skip_vault_pending() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-resplit");
    let escrow = dir.path().join("external-resplit.json");
    let pending = pending_path(&root);
    let pass = "resplit-pass-xx";
    let new_pass = "resplit-pass-yy";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    assert!(!pending.exists());

    let reset = bin()
        .env("KEEPER_NEW_PASSPHRASE", new_pass)
        .args([
            "passwd-reset",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        reset.status.success(),
        "passwd-reset: {}",
        String::from_utf8_lossy(&reset.stderr)
    );
    assert!(escrow.is_file());
    assert!(
        !pending.exists(),
        "passwd-reset with distinct --escrow must not create vault-root PENDING"
    );

    let rb = bin()
        .env("KEEPER_PASSPHRASE", new_pass)
        .args([
            "rebind",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        rb.status.success(),
        "rebind: {}",
        String::from_utf8_lossy(&rb.stderr)
    );
    assert!(escrow.is_file());
    assert!(
        !pending.exists(),
        "rebind with distinct --escrow must not create vault-root PENDING"
    );

    let rec = bin()
        .args([
            "recover",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        rec.status.success(),
        "recover after rebind: {}",
        String::from_utf8_lossy(&rec.stderr)
    );
}

#[test]
fn status_warns_when_legacy_pending_file_exists() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-legacy-pending");
    let escrow = dir.path().join("external-legacy.json");
    let pending = pending_path(&root);
    let pass = "legacy-pending-pass-xx";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    assert!(!pending.exists());

    fs::copy(&escrow, &pending).unwrap();
    let (st, body) = status_json(&root);
    assert_eq!(body["escrowDefaultExists"].as_bool(), Some(true));
    let warnings = body["warnings"].as_array().expect("legacy warnings");
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0]
        .as_str()
        .unwrap()
        .contains("remove the vault-root copy"));
    let stderr = String::from_utf8_lossy(&st.stderr);
    assert!(stderr.contains("co-locates the offline share"));
    assert!(
        pending.is_file(),
        "status must not auto-delete a legacy PENDING file"
    );

    fs::remove_file(&pending).unwrap();
    let (st2, body2) = status_json(&root);
    assert_eq!(body2["escrowDefaultExists"].as_bool(), Some(false));
    assert!(body2.get("warnings").is_none());
    let stderr2 = String::from_utf8_lossy(&st2.stderr);
    assert!(!stderr2.contains("co-locates the offline share"));
}

fn plant_legacy_pending(escrow: &std::path::Path, pending: &std::path::Path) -> Vec<u8> {
    fs::copy(escrow, pending).unwrap();
    fs::read(pending).unwrap()
}

fn assert_stale_pending_status(root: &std::path::Path, pending: &std::path::Path) {
    let (st, body) = status_json(root);
    assert_eq!(body["escrowDefaultExists"].as_bool(), Some(true));
    let warnings = body["warnings"].as_array().expect("stale warnings");
    assert_eq!(warnings.len(), 1);
    let warning = warnings[0].as_str().unwrap();
    assert!(
        warning.contains("stale and unusable after a re-split"),
        "json warning: {warning}"
    );
    assert!(
        warning.contains("do not move it offline"),
        "json warning: {warning}"
    );
    let stderr = String::from_utf8_lossy(&st.stderr);
    assert!(
        stderr.contains("stale and unusable after a re-split"),
        "stderr: {stderr}"
    );
    assert!(
        stderr.contains("do not move it offline"),
        "stderr: {stderr}"
    );
    assert!(
        pending.is_file(),
        "stale PENDING must stay on disk until the operator removes it"
    );
}

fn assert_meta_pending_stale(root: &std::path::Path) {
    let raw = fs::read_to_string(root.join("meta.json")).unwrap();
    let meta: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(meta["escrowPendingStale"].as_bool(), Some(true));
}

#[test]
fn passwd_reset_distinct_escrow_marks_legacy_pending_stale() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-reset-stale");
    let escrow = dir.path().join("external-reset-stale.json");
    let pending = pending_path(&root);
    let pass = "reset-stale-pass-xx";
    let new_pass = "reset-stale-pass-yy";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    let legacy_bytes = plant_legacy_pending(&escrow, &pending);

    let reset = bin()
        .env("KEEPER_NEW_PASSPHRASE", new_pass)
        .args([
            "passwd-reset",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        reset.status.success(),
        "passwd-reset: {}",
        String::from_utf8_lossy(&reset.stderr)
    );
    assert_eq!(
        fs::read(&pending).unwrap(),
        legacy_bytes,
        "passwd-reset must not overwrite or delete a leftover PENDING file"
    );
    assert_meta_pending_stale(&root);
    assert_stale_pending_status(&root, &pending);

    let stale_recover = bin()
        .args([
            "recover",
            "--escrow",
            pending.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !stale_recover.status.success(),
        "stale PENDING must not recover after re-split"
    );
    let stale_err = String::from_utf8_lossy(&stale_recover.stderr);
    assert!(
        stale_err.contains("aead failure"),
        "stale recover stderr: {stale_err}"
    );

    let rec = bin()
        .args([
            "recover",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        rec.status.success(),
        "recover current escrow: {}",
        String::from_utf8_lossy(&rec.stderr)
    );
}

#[test]
fn rebind_distinct_escrow_marks_legacy_pending_stale() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-rebind-stale");
    let escrow = dir.path().join("external-rebind-stale.json");
    let pending = pending_path(&root);
    let pass = "rebind-stale-pass-xx";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    let legacy_bytes = plant_legacy_pending(&escrow, &pending);

    let rb = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "rebind",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        rb.status.success(),
        "rebind: {}",
        String::from_utf8_lossy(&rb.stderr)
    );
    assert_eq!(
        fs::read(&pending).unwrap(),
        legacy_bytes,
        "rebind must not overwrite or delete a leftover PENDING file"
    );
    assert_meta_pending_stale(&root);
    assert_stale_pending_status(&root, &pending);
}

#[test]
fn status_quiet_after_stale_pending_removed() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-stale-removed");
    let escrow = dir.path().join("external-stale-removed.json");
    let pending = pending_path(&root);
    let pass = "stale-removed-pass-xx";
    let new_pass = "stale-removed-pass-yy";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    plant_legacy_pending(&escrow, &pending);

    let reset = bin()
        .env("KEEPER_NEW_PASSPHRASE", new_pass)
        .args([
            "passwd-reset",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        reset.status.success(),
        "passwd-reset: {}",
        String::from_utf8_lossy(&reset.stderr)
    );
    assert_stale_pending_status(&root, &pending);

    fs::remove_file(&pending).unwrap();
    let (st, body) = status_json(&root);
    assert_eq!(body["escrowDefaultExists"].as_bool(), Some(false));
    assert!(body.get("warnings").is_none());
    let stderr = String::from_utf8_lossy(&st.stderr);
    assert!(
        !stderr.contains("stale and unusable after a re-split"),
        "status must stay quiet after PENDING is removed: {stderr}"
    );
    assert!(
        !stderr.contains("co-locates the offline share"),
        "status must stay quiet after PENDING is removed: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn init_escrow_symlink_parent_dir_writes_resolved_path() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault");
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, root.join("lnk")).unwrap();

    let escrow_arg = root
        .join("lnk")
        .join("..")
        .join("escrow-PENDING-copy-to-usb.json");
    let resolved = dir.path().join("escrow-PENDING-copy-to-usb.json");
    let vault_pending = pending_path(&root);
    let pass = "symlink-escrow-pass-xx";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow_arg.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "init symlink escrow: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    assert!(
        resolved.is_file(),
        "requested escrow must land at parent-of-elsewhere: {}",
        resolved.display()
    );
    assert!(
        !vault_pending.exists(),
        "symlink + .. must not write vault-root PENDING"
    );

    let rec = bin()
        .args([
            "recover",
            "--escrow",
            resolved.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        rec.status.success(),
        "recover resolved escrow: {}",
        String::from_utf8_lossy(&rec.stderr)
    );
}

#[cfg(unix)]
#[test]
fn init_dangling_symlink_pending_name_fails_without_half_vault() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault");
    fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(dir.path().join("does-not-exist"), root.join("lnk")).unwrap();

    let escrow_arg = root
        .join("lnk")
        .join("..")
        .join("escrow-PENDING-copy-to-usb.json");
    let vault_pending = pending_path(&root);
    let parent_pending = dir.path().join("escrow-PENDING-copy-to-usb.json");
    let pass = "dangling-pending-pass-xx";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow_arg.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !init.status.success(),
        "dangling symlink pending escrow must fail: stdout={} stderr={}",
        String::from_utf8_lossy(&init.stdout),
        String::from_utf8_lossy(&init.stderr)
    );
    assert!(
        !vault_pending.exists(),
        "dangling symlink + .. must not write vault-root PENDING"
    );
    assert!(
        !parent_pending.exists(),
        "dangling symlink + .. must not write a resolved PENDING target"
    );
    assert!(
        !root.join("shares").join("passphrase.wrap.json").exists(),
        "failed init must not leave passphrase.wrap.json"
    );
    assert!(
        !root.join("meta.json").exists(),
        "failed init must not leave meta.json"
    );
}

#[cfg(unix)]
#[test]
fn init_dangling_symlink_outside_escrow_fails_without_half_vault() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault");
    fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(dir.path().join("does-not-exist"), root.join("lnk")).unwrap();

    let escrow_arg = root.join("lnk").join("..").join("outside-escrow.json");
    let vault_outside = root.join("outside-escrow.json");
    let parent_outside = dir.path().join("outside-escrow.json");
    let pass = "dangling-outside-pass-xx";

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow_arg.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !init.status.success(),
        "dangling symlink outside escrow must fail: stdout={} stderr={}",
        String::from_utf8_lossy(&init.stdout),
        String::from_utf8_lossy(&init.stderr)
    );
    assert!(
        !vault_outside.exists() && !parent_outside.exists(),
        "outside-escrow.json must not exist after failed init"
    );
    assert!(
        !root.join("shares").join("passphrase.wrap.json").exists(),
        "failed init must not leave passphrase.wrap.json"
    );
    assert!(
        !root.join("meta.json").exists(),
        "failed init must not leave meta.json"
    );
}

#[test]
fn custody_distribute_happy_path_opaque_bytes() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("vault-custody");
    let escrow = dir.path().join("owner-escrow.json");
    let pass = "custody-dist-pass-xx";
    let holder_home = dir.path().join("holder-laptop-1");
    fs::create_dir_all(&holder_home).unwrap();

    let init = bin()
        .env("KEEPER_PASSPHRASE", pass)
        .args([
            "init",
            "--escrow",
            escrow.to_str().unwrap(),
            "--root",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));

    let raw = fs::read(&escrow).unwrap();

    let dist = bin()
        .env_remove("KEEPER_PASSPHRASE")
        .env_remove("KEEPER_PASSPHRASE_FILE")
        .args([
            "custody",
            "distribute",
            "--escrow",
            escrow.to_str().unwrap(),
            "--owner-alias",
            "grok-bot",
            "--holder",
            &format!("laptop-1=local:{}", holder_home.display()),
            "--verify-complete",
        ])
        .output()
        .unwrap();
    assert!(
        dist.status.success(),
        "distribute: {}",
        String::from_utf8_lossy(&dist.stderr)
    );
    let body: serde_json::Value =
        serde_json::from_slice(&dist.stdout).expect("distribute json");
    assert_eq!(body["ok"].as_bool(), Some(true));
    assert_eq!(body["copied"].as_array().unwrap().len(), 1);

    let dest = holder_home
        .join("keeper-escrow")
        .join("peers")
        .join("grok-bot")
        .join("keeper-escrow.json");
    let on_holder = fs::read(&dest).unwrap();
    assert_eq!(on_holder, raw);
    let peer_json: serde_json::Value = serde_json::from_slice(&on_holder).unwrap();
    assert!(peer_json.get("id").is_some());
    assert!(peer_json.get("data").is_some());
    assert!(
        peer_json.get("ciphertext").is_none(),
        "holder must receive opaque ShareJson only, not sealed secrets"
    );
}

#[test]
fn custody_distribute_refuses_passphrase_co_ship() {
    let dir = tempdir().unwrap();
    let escrow = dir.path().join("escrow.json");
    let holder_home = dir.path().join("holder");
    fs::create_dir_all(&holder_home).unwrap();
    fs::write(&escrow, r#"{"id":1,"data":"dGVzdA=="}"#).unwrap();

    let dist = bin()
        .env("KEEPER_PASSPHRASE", "must-not-travel")
        .args([
            "custody",
            "distribute",
            "--escrow",
            escrow.to_str().unwrap(),
            "--owner-alias",
            "grok-bot",
            "--holder",
            &format!("laptop-1=local:{}", holder_home.display()),
        ])
        .output()
        .unwrap();
    assert!(!dist.status.success());
    let err = String::from_utf8_lossy(&dist.stderr);
    assert!(err.contains("KEEPER_PASSPHRASE"));
}

#[test]
fn custody_distribute_skips_offline_without_hitl() {
    let dir = tempdir().unwrap();
    let escrow = dir.path().join("escrow.json");
    fs::write(&escrow, r#"{"id":1,"data":"dGVzdA=="}"#).unwrap();
    let offline = dir.path().join("does-not-exist-yet");

    let dist = bin()
        .env_remove("KEEPER_PASSPHRASE")
        .args([
            "custody",
            "distribute",
            "--escrow",
            escrow.to_str().unwrap(),
            "--owner-alias",
            "grok-bot",
            "--holder",
            &format!("mac-mini=local:{}", offline.display()),
        ])
        .output()
        .unwrap();
    assert_eq!(dist.status.code(), Some(2));
    let body: serde_json::Value =
        serde_json::from_slice(&dist.stdout).expect("distribute json");
    assert_eq!(body["ok"].as_bool(), Some(false));
    assert_eq!(body["skipped"].as_array().unwrap().len(), 1);
    assert!(
        body["skipped"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("offline")
    );
}
