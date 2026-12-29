use std::fs;
use std::path::{Path, PathBuf};

use razerautopollingrate::config::app_config::{
    read_app_config, try_read_app_config, write_app_config, AppSettings,
};
use razerautopollingrate::config::migration::{ensure_config_file, AppPaths};
use razerautopollingrate::config::rules::parse_process_config;
use razerautopollingrate::config::store::PersistentStore;
use tempfile::TempDir;

fn backup(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

#[test]
fn json_recovers_zero_filled_primary_without_losing_unknown_keys() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    fs::write(&path, r#"{"extraKey":42}"#).unwrap();
    let mut store = PersistentStore::load(&path).unwrap();
    store.set("updates.lastCheckedAt", &123i64).unwrap();
    let original = fs::read(backup(&path)).unwrap();
    fs::write(&path, [0; 292]).unwrap();
    let mut recovered = PersistentStore::load(&path).unwrap();
    assert!(recovered.recovered_from_backup());
    assert_eq!(recovered.get::<i64>("extraKey"), Some(42));
    recovered.set("updates.lastCheckedAt", &456i64).unwrap();
    assert_eq!(fs::read(backup(&path)).unwrap(), original);
    assert_eq!(
        PersistentStore::load(&path)
            .unwrap()
            .get::<i64>("updates.lastCheckedAt"),
        Some(456)
    );
}

#[test]
fn json_first_save_can_recover_missing_primary() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    let mut store = PersistentStore::load(&path).unwrap();
    store.set("extraKey", &42i64).unwrap();
    fs::remove_file(&path).unwrap();
    assert_eq!(
        PersistentStore::load(&path).unwrap().get::<i64>("extraKey"),
        Some(42)
    );
}

#[test]
fn json_rejects_two_corrupt_copies_without_modifying_either() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    fs::write(&path, [0; 292]).unwrap();
    fs::write(backup(&path), b"not json").unwrap();
    assert!(PersistentStore::load(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), [0; 292]);
    assert_eq!(fs::read(backup(&path)).unwrap(), b"not json");
}

#[test]
fn ini_restores_polling_rates_and_apex_rule_after_zero_fill() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.ini");
    let settings = AppSettings {
        inactive_polling_rate: 125,
        ..Default::default()
    };
    let rules = parse_process_config("r5apex.exe 4000 turbo=on").entries;
    write_app_config(&path, &settings, &rules, &[], &[]).unwrap();
    let saved = fs::read(&path).unwrap();
    fs::write(&path, vec![0; saved.len()]).unwrap();
    let recovered = read_app_config(&path);
    assert_eq!(recovered.settings.inactive_polling_rate, 125);
    assert_eq!(recovered.entries, rules);
    assert!(recovered.warnings.iter().any(|w| w.contains("backup")));
    write_app_config(&path, &settings, &rules, &[], &[]).unwrap();
    assert_eq!(fs::read(backup(&path)).unwrap(), saved);
    assert_eq!(fs::read(&path).unwrap(), saved);
}

#[test]
fn ini_missing_primary_does_not_trigger_legacy_migration_over_backup() {
    let dir = TempDir::new().unwrap();
    let paths = AppPaths::from_user_data_dir(dir.path());
    let settings = AppSettings {
        inactive_polling_rate: 125,
        ..Default::default()
    };
    let rules = parse_process_config("r5apex.exe 4000").entries;
    write_app_config(&paths.config_ini, &settings, &rules, &[], &[]).unwrap();
    fs::remove_file(&paths.config_ini).unwrap();
    let legacy = PersistentStore::load(&paths.store_json).unwrap();
    ensure_config_file(&paths, &legacy, &mut |_| {}).unwrap();
    let recovered = read_app_config(&paths.config_ini);
    assert_eq!(recovered.settings.inactive_polling_rate, 125);
    assert_eq!(recovered.entries, rules);
}

#[test]
fn ini_second_save_preserves_previous_valid_snapshot() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.ini");
    let settings = AppSettings {
        inactive_polling_rate: 125,
        ..Default::default()
    };
    let rules = parse_process_config("r5apex.exe 4000").entries;
    write_app_config(&path, &settings, &rules, &[], &[]).unwrap();
    let first = fs::read(&path).unwrap();
    let updated = AppSettings {
        inactive_polling_rate: 250,
        ..settings
    };
    write_app_config(&path, &updated, &rules, &[], &[]).unwrap();
    assert_eq!(fs::read(backup(&path)).unwrap(), first);
    assert_eq!(read_app_config(&path).settings.inactive_polling_rate, 250);
}

#[test]
fn ini_write_failure_keeps_last_good_primary() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.ini");
    let settings = AppSettings {
        inactive_polling_rate: 125,
        ..Default::default()
    };
    write_app_config(&path, &settings, &[], &[], &[]).unwrap();
    let original = fs::read(&path).unwrap();
    let backup_path = backup(&path);
    if backup_path.is_file() {
        fs::remove_file(&backup_path).unwrap();
    }
    fs::create_dir(&backup_path).unwrap();
    let updated = AppSettings {
        inactive_polling_rate: 250,
        ..settings
    };
    assert!(write_app_config(&path, &updated, &[], &[], &[]).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn ini_refuses_to_replace_two_corrupt_copies_with_defaults() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.ini");
    fs::write(&path, [0; 64]).unwrap();
    fs::write(backup(&path), b"unrecognized contents").unwrap();
    assert!(try_read_app_config(&path).is_err());
    assert!(!read_app_config(&path).warnings.is_empty());
    assert!(write_app_config(&path, &AppSettings::default(), &[], &[], &[]).is_err());
    assert_eq!(fs::read(&path).unwrap(), [0; 64]);
    assert_eq!(fs::read(backup(&path)).unwrap(), b"unrecognized contents");
}

#[test]
fn json_write_failure_keeps_last_good_primary() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    fs::write(&path, r#"{"extraKey":42}"#).unwrap();
    let mut store = PersistentStore::load(&path).unwrap();
    let original = fs::read(&path).unwrap();
    fs::create_dir(backup(&path)).unwrap();
    assert!(store.set("extraKey", &99i64).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn valid_json_primary_wins_and_repairs_bad_backup_on_save() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    fs::write(&path, r#"{"extraKey":42}"#).unwrap();
    fs::write(backup(&path), b"[]").unwrap();
    let mut store = PersistentStore::load(&path).unwrap();
    assert!(!store.recovered_from_backup());
    store.set("extraKey", &99i64).unwrap();
    assert_eq!(fs::read(backup(&path)).unwrap(), br#"{"extraKey":42}"#);
    assert_eq!(
        PersistentStore::load(&path).unwrap().get::<i64>("extraKey"),
        Some(99)
    );
}

#[test]
fn json_empty_primary_recovers_but_blank_store_without_backup_is_not_reset() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    fs::write(&path, b"").unwrap();
    assert!(PersistentStore::load(&path).is_err());
    fs::write(backup(&path), br#"{"extraKey":42}"#).unwrap();
    let store = PersistentStore::load(&path).unwrap();
    assert!(store.recovered_from_backup());
    assert_eq!(store.get::<i64>("extraKey"), Some(42));
}

#[test]
fn legacy_partial_ini_is_not_overwritten_by_backup() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.ini");
    fs::write(&path, "[settings]\ninactive_polling_rate=125\n").unwrap();
    fs::write(backup(&path), "[settings]\ninactive_polling_rate=250\n").unwrap();
    let loaded = try_read_app_config(&path).unwrap();
    assert_eq!(loaded.settings.inactive_polling_rate, 125);
    assert!(loaded.warnings.is_empty());
}

#[cfg(windows)]
#[test]
fn locked_primary_is_not_deleted_if_atomic_replacement_fails() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = TempDir::new().unwrap();
    let path = dir.path().join("config.json");
    fs::write(&path, br#"{"extraKey":42}"#).unwrap();
    let mut store = PersistentStore::load(&path).unwrap();
    let original = fs::read(&path).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ only; no sharing for deletion/replacement.
        .open(&path)
        .unwrap();
    assert!(store.set("extraKey", &99i64).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read(backup(&path)).unwrap(), original);
    drop(lock);
    store.save().unwrap();
    assert_eq!(
        PersistentStore::load(&path).unwrap().get::<i64>("extraKey"),
        Some(99)
    );
}

#[test]
fn startup_seeds_backups_for_existing_configs_without_rewriting_primary() {
    let dir = TempDir::new().unwrap();
    let json = dir.path().join("config.json");
    let ini = dir.path().join("config.ini");
    let json_data = br#"{"extraKey":42}"#;
    let ini_data = b"[settings]\ninactive_polling_rate=125\n";
    fs::write(&json, json_data).unwrap();
    fs::write(&ini, ini_data).unwrap();
    let store = PersistentStore::load(&json).unwrap();
    store.ensure_backup().unwrap();
    razerautopollingrate::config::app_config::ensure_config_backup(&ini).unwrap();
    assert_eq!(fs::read(backup(&json)).unwrap(), json_data);
    assert_eq!(fs::read(backup(&ini)).unwrap(), ini_data);
    assert_eq!(fs::read(&json).unwrap(), json_data);
    assert_eq!(fs::read(&ini).unwrap(), ini_data);
    // Startup must not rotate an already valid older snapshot.
    fs::write(&json, br#"{"extraKey":99}"#).unwrap();
    fs::write(&ini, b"[settings]\ninactive_polling_rate=250\n").unwrap();
    PersistentStore::load(&json)
        .unwrap()
        .ensure_backup()
        .unwrap();
    razerautopollingrate::config::app_config::ensure_config_backup(&ini).unwrap();
    assert_eq!(fs::read(backup(&json)).unwrap(), json_data);
    assert_eq!(fs::read(backup(&ini)).unwrap(), ini_data);
}
