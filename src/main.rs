#![windows_subsystem = "windows"]

use std::path::PathBuf;
use std::sync::Arc;

use razerautopollingrate::app::controller::run_native_app;
use razerautopollingrate::hardware::discovery::DiscoverySummary;
use razerautopollingrate::hardware::pulsar_backend::{
    CrazyLightDiscoveryCache, PulsarCrazyLightBackend,
};
use razerautopollingrate::hardware::pulsar_validation::{
    run_crazylight_probe, validate_crazylight_polling_write,
};
use razerautopollingrate::hardware::win_hid::close_all_native_hid_output_handles;
use razerautopollingrate::hardware::win_usb_enum::list_usb_devices_native;
use razerautopollingrate::platform::single_instance::SingleInstanceGuard;
use razerautopollingrate::updater::installer::{
    run_in_place_update_worker, run_installer_update_worker,
};
use razerautopollingrate::updater::version::current_app_display_version;

#[cfg(windows)]
fn attach_parent_console() {
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
    use windows::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
    };
    unsafe {
        let needs_console = match GetStdHandle(STD_OUTPUT_HANDLE) {
            Ok(h) if !h.is_invalid() && h != INVALID_HANDLE_VALUE && !h.0.is_null() => {
                GetFileType(h) == FILE_TYPE_UNKNOWN
            }
            _ => true,
        };
        if needs_console {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(not(windows))]
fn attach_parent_console() {}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--print-version") {
        attach_parent_console();
        println!("{}", current_app_display_version());
        return;
    }

    if args.iter().any(|a| a == "--smoke-usb") {
        attach_parent_console();
        match list_usb_devices_native() {
            Ok(devices) => {
                let summary = DiscoverySummary::classify(&devices);
                println!(
                    "USB/HID smoke OK: {} total devices ({} Razer, {} CrazyLight, {} unknown Pulsar, {} Logitech receiver)",
                    devices.len(),
                    summary.supported_razer.len(),
                    summary.known_crazylight.len(),
                    summary.unknown_pulsar.len(),
                    summary.logitech_receivers.len()
                );
                for dev in &summary.supported_razer {
                    println!("  Razer: {:04x}:{:04x}", dev.vendor_id, dev.product_id);
                }
                for dev in &summary.known_crazylight {
                    println!("  CrazyLight: {:04x}:{:04x}", dev.vendor_id, dev.product_id);
                }
                for dev in &summary.unknown_pulsar {
                    println!(
                        "  Unknown Pulsar (diagnostics-only): {:04x}:{:04x}",
                        dev.vendor_id, dev.product_id
                    );
                }
                std::process::exit(0);
            }
            Err(err) => {
                eprintln!("USB/HID smoke failed: {err}");
                std::process::exit(1);
            }
        }
    }

    if args.iter().any(|a| a == "--probe-pulsar") {
        attach_parent_console();
        let devices = match list_usb_devices_native() {
            Ok(d) => d,
            Err(err) => {
                eprintln!("USB enumeration failed: {err}");
                std::process::exit(1);
            }
        };
        let cache = Arc::new(CrazyLightDiscoveryCache::new());
        #[cfg(windows)]
        let hid = razerautopollingrate::hardware::win_hid::native_hid_platform();
        #[cfg(windows)]
        let result = run_crazylight_probe(
            &devices,
            |pid, serial| {
                let backend = PulsarCrazyLightBackend::new(
                    hid,
                    Arc::clone(&cache),
                    Some(pid),
                    serial,
                    false, // read-only probe!
                )?;
                Ok(Box::new(backend))
            },
            |line| println!("{line}"),
        );
        close_all_native_hid_output_handles();

        #[cfg(windows)]
        {
            if let Some(probe) = result.probe {
                println!(
                    "Probe result: PID=0x{:04x}, profile={}, rate={} Hz, battery={:?}%, charging={:?}, voltage={:?} mV",
                    probe.product_id,
                    probe.active_profile,
                    probe.polling_rate,
                    probe.battery_percent,
                    probe.charging,
                    probe.voltage_mv
                );
                std::process::exit(0);
            }
            if let Some(err) = result.error {
                eprintln!("{err}");
                std::process::exit(1);
            }
            println!("No supported Pulsar CrazyLight connected.");
            std::process::exit(0);
        }
    }

    if args.iter().any(|a| a == "--validate-pulsar-write") {
        attach_parent_console();
        let requested_target = arg_value(&args, "--target").and_then(|s| s.parse::<u32>().ok());
        let cache = Arc::new(CrazyLightDiscoveryCache::new());
        #[cfg(windows)]
        {
            let hid = razerautopollingrate::hardware::win_hid::native_hid_platform();
            let mut backend = match PulsarCrazyLightBackend::new(hid, cache, None, None, true) {
                Ok(b) => b,
                Err(err) => {
                    eprintln!("Failed to initialize CrazyLight backend: {err}");
                    std::process::exit(1);
                }
            };
            let res = validate_crazylight_polling_write(&mut backend, requested_target);
            close_all_native_hid_output_handles();
            match res {
                Ok(info) => {
                    println!(
                        "CrazyLight write validation succeeded: profile {}, {} Hz -> {} Hz -> restored {} Hz",
                        info.original_profile,
                        info.original_rate,
                        info.target_rate,
                        info.restored_rate
                    );
                    std::process::exit(0);
                }
                Err(err) => {
                    eprintln!("CrazyLight write validation failed: {err}");
                    std::process::exit(1);
                }
            }
        }
    }

    if args.iter().any(|a| a == "--apply-in-place-update") {
        let parent_pid = arg_value(&args, "--parent-pid")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let staged_dir = PathBuf::from(arg_value(&args, "--staged-dir").unwrap_or_default());
        let install_dir = PathBuf::from(arg_value(&args, "--install-dir").unwrap_or_default());
        let target_exe = PathBuf::from(arg_value(&args, "--target-exe").unwrap_or_default());
        let ready_file = PathBuf::from(arg_value(&args, "--ready-file").unwrap_or_default());
        let startup_log = PathBuf::from(arg_value(&args, "--startup-log").unwrap_or_default());
        let log_file = PathBuf::from(arg_value(&args, "--log-file").unwrap_or_default());
        let code = run_in_place_update_worker(
            parent_pid,
            &staged_dir,
            &install_dir,
            &target_exe,
            &ready_file,
            &startup_log,
            &log_file,
        );
        std::process::exit(code);
    }

    if args.iter().any(|a| a == "--apply-installer-update") {
        let parent_pid = arg_value(&args, "--parent-pid")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let installer_path =
            PathBuf::from(arg_value(&args, "--installer-path").unwrap_or_default());
        let relaunch_exe = PathBuf::from(arg_value(&args, "--relaunch-exe").unwrap_or_default());
        let ready_file = PathBuf::from(arg_value(&args, "--ready-file").unwrap_or_default());
        let startup_log = PathBuf::from(arg_value(&args, "--startup-log").unwrap_or_default());
        let log_file = PathBuf::from(arg_value(&args, "--log-file").unwrap_or_default());
        let code = run_installer_update_worker(
            parent_pid,
            &installer_path,
            &relaunch_exe,
            &ready_file,
            &startup_log,
            &log_file,
        );
        std::process::exit(code);
    }

    // Standard single-instance tray app launch
    let _single_instance = match SingleInstanceGuard::try_acquire() {
        Some(guard) => guard,
        None => std::process::exit(0),
    };

    let code = run_native_app();
    std::process::exit(code);
}
