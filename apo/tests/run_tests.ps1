# run_tests.ps1 - tests sans installation (aucune ecriture HKLM, aucun service touche).
#   powershell -ExecutionPolicy Bypass -File tests\run_tests.ps1 [-Wav <in.wav>] [-NoBuild]
param(
    [string]$Wav = '',
    [switch]$NoBuild
)
$ErrorActionPreference = 'Stop'
$apo = Split-Path -Parent $PSScriptRoot
$root = Split-Path -Parent $apo
if (-not $Wav) { $Wav = Join-Path $root 'testdata\librivox\mix_clavier_5dB.wav' }
$out = Join-Path $PSScriptRoot 'out'
New-Item -ItemType Directory -Force $out | Out-Null
$fail = 0

if (-not $NoBuild) {
    & cmd.exe /c "`"$apo\build.cmd`"" | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'build echoue' }
}

Write-Host "`n== 1. Reference rxvoice-cli (preset normal, blocs 480, latence compensee)"
$ref = Join-Path $out 'ref_normal.wav'
& (Join-Path $root 'target\release\rxvoice-cli.exe') process $Wav $ref --preset normal | Out-Host
if ($LASTEXITCODE -ne 0) { throw 'rxvoice-cli process echoue' }

Write-Host "`n== 2. Registre genere par install.ps1 -ExportReg (dry-run) vs disposition attendue"
$regDir = Join-Path $out 'reg'
& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $apo 'install.ps1') -ExportReg $regDir | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'install.ps1 -ExportReg echoue' }
$gen = Get-Content -Encoding Unicode (Join-Path $regDir 'com_registration.reg') | Where-Object { $_ -ne '' }
$exp = Get-Content -Encoding Unicode (Join-Path $PSScriptRoot 'expected_registration.reg') | Where-Object { $_ -ne '' }
$d = Compare-Object $exp $gen -SyncWindow 0
if ($d) { $fail++; Write-Host '  [FAIL] difference :'; $d | Format-Table -AutoSize | Out-Host }
else { Write-Host "  [OK]   com_registration.reg identique a expected_registration.reg ($($gen.Count) lignes)" }
$ep = Get-Content -Encoding Unicode (Join-Path $regDir 'endpoint_changes.reg') -Raw
foreach ($needle in @('{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},6"="{9D47ECE5-1D24-4C2C-9B6C-A3AACB6FC62A}"',
                      '"{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5"=dword:00000000',
                      '"DisableProtectedAudioDG"=dword:00000001')) {
    if ($ep.Contains($needle)) { Write-Host "  [OK]   endpoint_changes.reg contient $needle" }
    else { $fail++; Write-Host "  [FAIL] endpoint_changes.reg sans $needle" }
}

Write-Host "`n== 3. Dry-runs (variantes)"
foreach ($a in @(@('-Slot', 'SFX', '-DryRun'), @('-Slot', 'MFX', '-RemoveVendorFx', '-DryRun'))) {
    $o = & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $apo 'install.ps1') @a 2>&1 | Out-String
    if ($LASTEXITCODE -eq 0 -and $o -match 'Aucune modification') { Write-Host "  [OK]   install.ps1 $($a -join ' ')" }
    else { $fail++; Write-Host "  [FAIL] install.ps1 $($a -join ' ')`n$o" }
}
$o = & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $apo 'uninstall.ps1') -DryRun 2>&1 | Out-String
if ($LASTEXITCODE -eq 0 -and $o -match 'Aucune modification') { Write-Host "  [OK]   uninstall.ps1 -DryRun" }
else { $fail++; Write-Host "  [FAIL] uninstall.ps1 -DryRun`n$o" }

Write-Host "`n== 4. Hote APO en processus (rxapo-test)"
& (Join-Path $apo 'bin\rxapo-test.exe') (Join-Path $apo 'bin\rxvoice_apo.dll') $Wav $ref (Join-Path $apo 'bin\rxapo-ctl.exe') $out --check-reg (Join-Path $regDir 'com_registration.reg') | Out-Host
if ($LASTEXITCODE -ne 0) { $fail++ }

Write-Host ''
if ($fail) { Write-Host "ECHEC ($fail)"; exit 1 } else { Write-Host 'TOUT EST OK'; exit 0 }
