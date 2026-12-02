#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs::{self, File};
use std::io;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use flate2::read::GzDecoder;

const APP_EXE_GZ: &[u8] = include_bytes!("../../installer/app.exe.gz");
const README_TXT: &[u8] = include_bytes!("../../installer/README.txt");
const UNINSTALL_PS1: &[u8] = include_bytes!("../../installer/uninstall.ps1");

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn main() {
    if let Err(err) = run_install() {
        show_msg_box(&format!("Installation failed:\n{}", err), true);
    }
}

fn run_install() -> Result<(), String> {
    let local_app_data = std::env::var("LOCALAPPDATA")
        .map_err(|_| "Could not read LOCALAPPDATA environment variable".to_string())?;
    let install_dir = PathBuf::from(&local_app_data).join("SignQuoterGlobal");
    fs::create_dir_all(&install_dir)
        .map_err(|e| format!("Failed to create install directory: {}", e))?;

    // Close any running instance before upgrading
    let _ = Command::new("taskkill")
        .args(["/F", "/IM", "SignQuoter.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let _ = Command::new("taskkill")
        .args(["/F", "/IM", "sign-quoter-global.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    // 1. Extract main executable
    let exe_path = install_dir.join("SignQuoter.exe");
    let mut decoder = GzDecoder::new(APP_EXE_GZ);
    let mut out_file = File::create(&exe_path).map_err(|e| {
        format!(
            "Failed to write executable (please close SignQuoter if running): {}",
            e
        )
    })?;
    io::copy(&mut decoder, &mut out_file)
        .map_err(|e| format!("Failed to extract executable: {}", e))?;
    drop(out_file);

    // 2. Write README and uninstaller
    fs::write(install_dir.join("README.txt"), README_TXT)
        .map_err(|e| format!("Failed to write README.txt: {}", e))?;
    fs::write(install_dir.join("uninstall.ps1"), UNINSTALL_PS1)
        .map_err(|e| format!("Failed to write uninstall.ps1: {}", e))?;
    fs::write(
        install_dir.join("uninstall.cmd"),
        "@echo off\r\npowershell -NoProfile -ExecutionPolicy Bypass -File \"%~dp0uninstall.ps1\"\r\n",
    )
    .map_err(|e| format!("Failed to write uninstall.cmd: {}", e))?;

    // 3. Create Desktop shortcut, Start Menu shortcut, and Windows Uninstall registry entry
    let dir_str = install_dir.to_string_lossy().replace('\'', "''");
    let exe_str = exe_path.to_string_lossy().replace('\'', "''");
    let ps_script = format!(
        r#"
$ErrorActionPreference = 'SilentlyContinue'
$AppName = 'SignQuoter Global'
$InstallDir = '{dir}'
$ExeTarget = '{exe}'
$WshShell = New-Object -ComObject WScript.Shell
$DesktopLnk = Join-Path ([Environment]::GetFolderPath('Desktop')) "$AppName.lnk"
$sc1 = $WshShell.CreateShortcut($DesktopLnk)
$sc1.TargetPath = $ExeTarget
$sc1.WorkingDirectory = $InstallDir
$sc1.Description = 'Sign & Channel Letter Drawing/Image Estimator (Global USD Edition)'
$sc1.Save()

$StartDir = Join-Path ([Environment]::GetFolderPath('Programs')) $AppName
New-Item -ItemType Directory -Path $StartDir -Force | Out-Null
$sc2 = $WshShell.CreateShortcut((Join-Path $StartDir "$AppName.lnk"))
$sc2.TargetPath = $ExeTarget
$sc2.WorkingDirectory = $InstallDir
$sc2.Description = 'Sign & Channel Letter Drawing/Image Estimator (Global USD Edition)'
$sc2.Save()

$RegPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\SignQuoterGlobal'
New-Item -Path $RegPath -Force | Out-Null
Set-ItemProperty -Path $RegPath -Name 'DisplayName' -Value $AppName
Set-ItemProperty -Path $RegPath -Name 'DisplayVersion' -Value '1.0.0'
Set-ItemProperty -Path $RegPath -Name 'Publisher' -Value 'SignQuoter'
Set-ItemProperty -Path $RegPath -Name 'InstallLocation' -Value $InstallDir
Set-ItemProperty -Path $RegPath -Name 'DisplayIcon' -Value $ExeTarget
Set-ItemProperty -Path $RegPath -Name 'UninstallString' -Value "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$InstallDir\uninstall.ps1`""
Set-ItemProperty -Path $RegPath -Name 'NoModify' -Value 1 -Type DWord
Set-ItemProperty -Path $RegPath -Name 'NoRepair' -Value 1 -Type DWord
"#,
        dir = dir_str,
        exe = exe_str
    );

    let _ = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps_script])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    show_msg_box(
        "SignQuoter Global v1.0 has been installed!\n\nDesktop and Start Menu shortcuts have been created. Click OK to launch the app.",
        false,
    );

    // 4. Launch app
    let _ = Command::new(&exe_path).current_dir(&install_dir).spawn();
    Ok(())
}

fn show_msg_box(msg: &str, is_error: bool) {
    let icon = if is_error { "Error" } else { "Information" };
    let safe = msg.replace('\'', "''").replace('\n', "`n");
    let script = format!(
        "Add-Type -AssemblyName PresentationFramework; [System.Windows.MessageBox]::Show('{}', 'SignQuoter Global Setup', 'OK', '{}') | Out-Null",
        safe, icon
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}
