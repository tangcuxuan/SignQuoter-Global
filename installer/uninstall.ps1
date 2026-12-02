$AppName = "SignQuoter Global"
$InstallDir = Join-Path $env:LOCALAPPDATA "SignQuoterGlobal"

Add-Type -AssemblyName PresentationFramework
$ans = [System.Windows.MessageBox]::Show(
    "Are you sure you want to uninstall $AppName?",
    "Uninstall $AppName",
    [System.Windows.MessageBoxButton]::YesNo,
    [System.Windows.MessageBoxImage]::Question
)
if ($ans -ne [System.Windows.MessageBoxResult]::Yes) {
    exit 0
}

Get-Process -Name "SignQuoter","sign-quoter-global" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 300

$DesktopLnk = Join-Path ([Environment]::GetFolderPath("Desktop")) "$AppName.lnk"
Remove-Item $DesktopLnk -Force -ErrorAction SilentlyContinue

$StartMenuDir = Join-Path ([Environment]::GetFolderPath("Programs")) $AppName
Remove-Item $StartMenuDir -Recurse -Force -ErrorAction SilentlyContinue

Remove-Item "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\SignQuoterGlobal" -Recurse -Force -ErrorAction SilentlyContinue

Start-Process -FilePath "cmd.exe" -ArgumentList "/c timeout /t 2 /nobreak >nul & rmdir /s /q `"$InstallDir`"" -WindowStyle Hidden

[System.Windows.MessageBox]::Show(
    "$AppName has been uninstalled.",
    "Uninstall Complete",
    [System.Windows.MessageBoxButton]::OK,
    [System.Windows.MessageBoxImage]::Information
) | Out-Null
