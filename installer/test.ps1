# Installs, updates and removes the real app, so it only runs on the throwaway machines of GitHub.
if (!$env:GITHUB_ACTIONS) { throw 'This changes the installed app of whoever runs it.' }
$ErrorActionPreference = 'Stop'
trap { "::error::$_ (line $($_.InvocationInfo.ScriptLineNumber))"; exit 1 }
$app = 'LectureNexus'
$entry = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$app"
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
if (!(Test-Path $run)) { New-Item $run | Out-Null }  # missing until something starts with Windows
$links = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\$app.lnk", "$([Environment]::GetFolderPath('Desktop'))\$app.lnk"
$ping = "$env:SystemRoot\System32\PING.EXE"

function Check($what, $ok) { if ($ok) { "ok    $what" } else { throw "FAILED: $what" } }
function Setup($file) { $p = Start-Process ".\$file" '/S' -Wait -PassThru; Check "$file ends well" ($p.ExitCode -eq 0) }
function Target($link) { (New-Object -ComObject WScript.Shell).CreateShortcut($link).TargetPath }
# With _? the uninstaller stays where it is, so that it can be waited for.
function Remove-App($dir) { (Start-Process "$dir\uninstall.exe" "/S _?=$dir" -Wait -PassThru).ExitCode }
function Check-Installed($dir) {
    Check 'the app is the published one' ((Get-FileHash "$dir\$app.exe").Hash -eq (Get-FileHash "app\$app.exe").Hash)
    Check 'nothing is left of the update' (!(Test-Path "$dir\$app.part") -and !(Test-Path "$dir\$app.old.exe"))
    foreach ($link in $links) { Check "shortcut $link" ((Target $link) -eq "$dir\$app.exe") }
    $e = Get-ItemProperty $entry
    $e | Format-List Display*, Publisher, Install*, *Uninstall*, EstimatedSize | Out-String
    Check 'the version is that of the app' ((Get-Item "app\$app.exe").VersionInfo.FileVersion -like "$($e.DisplayVersion)*")
    Check 'Windows removes it with the uninstaller' ($e.UninstallString -eq "`"$dir\uninstall.exe`"")
}
function Check-Gone($dir) {
    Check 'the app, its shortcuts and its entry are gone' (!(Test-Path "$dir\$app.exe") -and !(Test-Path $links[0]) -and !(Test-Path $links[1]) -and !(Test-Path $entry))
    Check 'it does not start with Windows' (!(Get-ItemProperty $run).$app)
}

$dir = "$env:LOCALAPPDATA\Programs\$app"
$data, $config = "$env:LOCALAPPDATA\$app\data", "$env:APPDATA\$app\config"

'--- over a copy that installed itself, as all versions up to 0.7.0 did'
Start-Process "app\$app.exe" 'install' -Wait
Check 'the old way installs' (Test-Path "$dir\$app.exe")
New-ItemProperty $run $app -Value '"C:\Downloads\LectureNexus.exe" --tray' -Force | Out-Null
Setup "$app-Setup.exe"
Check-Installed $dir
Check 'it starts with Windows from its new place' ((Get-ItemProperty $run).$app -eq "`"$dir\$app.exe`" --tray")

'--- repair'
Set-Content "$dir\$app.exe" 'damaged'
Remove-Item $links
Setup "$app-Setup.exe"
Check-Installed $dir

'--- the app runs'
$p = Start-Process "$dir\$app.exe" 'notes missing.txt' -Wait -PassThru
Check 'its command line answers' ($p.ExitCode -eq 1)

'--- removing keeps settings and keys'
New-Item $config -ItemType Directory -Force | Out-Null
Set-Content "$config\config.toml" ''
foreach ($key in 'Google Gemini', 'Notion') { Start-Process cmdkey "/generic:`"$app/$key`" /user:test /pass:test" -Wait -NoNewWindow }
Check 'the uninstaller ends well' ((Remove-App $dir) -eq 0)
Check-Gone $dir
Check 'the settings stay' (Test-Path "$config\config.toml")
Check 'the keys stay' ((cmdkey /list | Select-String "$app/").Count -eq 2)
Start-Sleep 5  # the app tidies its folder a little later

'--- while it is working'
Setup 'small.exe'
$busy = Start-Process "$dir\$app.exe" '-t 127.0.0.1' -PassThru -WindowStyle Hidden
Check 'the uninstaller refuses' ((Remove-App $dir) -eq 2)
Check 'the app stays installed' ((Test-Path "$dir\$app.exe") -and (Test-Path $entry) -and !$busy.HasExited)
Setup "$app-Setup.exe"
Check 'an update does not end it' (!$busy.HasExited)
Check 'and is in place' ((Get-FileHash "$dir\$app.exe").Hash -eq (Get-FileHash "app\$app.exe").Hash)
$busy.Kill(); $busy.WaitForExit()

'--- removing everything'
Setup 'small.exe'
Check 'the uninstaller ends well' ((Remove-App $dir) -eq 0)
Check-Gone $dir
Check 'the settings are gone' (!(Test-Path $config) -and !(Test-Path $data))
Check 'the keys are gone' ((cmdkey /list | Out-String) -notmatch $app)
