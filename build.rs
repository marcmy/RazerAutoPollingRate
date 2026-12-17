use std::fs;
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build-version.txt");
    println!("cargo:rerun-if-changed=src/assets/app.ico");
    println!("cargo:rerun-if-env-changed=RAPR_DISPLAY_VERSION");

    let display_version = std::env::var("RAPR_DISPLAY_VERSION")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            fs::read_to_string("build-version.txt")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_default();

    println!("cargo:rustc-env=RAPR_DISPLAY_VERSION={display_version}");

    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        if Path::new("src/assets/app.ico").exists() {
            res.set_icon("src/assets/app.ico");
        }
        res.set("ProductName", "Razer Auto Polling Rate");
        res.set(
            "FileDescription",
            "Automatically adjust polling rate for Razer and Pulsar gaming mice",
        );
        res.set("OriginalFilename", "razerautopollingrate.exe");
        res.set("InternalName", "razerautopollingrate");
        if !display_version.is_empty() {
            res.set("ProductVersion", &display_version);
            res.set("FileVersion", &display_version);
        }
        res.set_manifest(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" processorArchitecture="*" name="marcmy.RazerAutoPollingRate" type="win32"/>
  <description>Razer Auto Polling Rate</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>"#,
        );
        if let Err(err) = res.compile() {
            panic!("Failed to compile Windows resources: {err}");
        }
    }
}
