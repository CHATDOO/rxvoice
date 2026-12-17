<#
.SYNOPSIS
  Desinstalle l'APO rxvoice et restaure exactement les cles sauvegardees. A lancer en ADMINISTRATEUR.

.DESCRIPTION
  Utilise C:\Program Files\rxvoice-apo\backup\ (cree par install.ps1) :
   1. FxProperties : supprime chaque valeur touchee, puis reimporte l'export complet d'origine
      (FxProperties_original.reg) => cle identique a l'avant-installation
   2. DisableProtectedAudioDG : remis a sa valeur d'origine (ou supprime s'il n'existait pas)
   3. arret audio, suppression CLSID + AudioEngine\AudioProcessingObjects\{CLSID}, des fichiers
      (Program Files\rxvoice-apo) et de ProgramData\rxvoice-apo (sauf -KeepSettings), redemarrage audio
  -DryRun affiche tout sans rien modifier.
.EXAMPLE
  powershell -ExecutionPolicy Bypass -File "C:\Program Files\rxvoice-apo\uninstall.ps1" -DryRun
  powershell -ExecutionPolicy Bypass -File "C:\Program Files\rxvoice-apo\uninstall.ps1"
#>
[CmdletBinding()]
param(
    [switch]$DryRun,
    [switch]$KeepSettings,
    [switch]$NoRestart
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'rxapo_common.ps1')
$tag = if ($DryRun) { '[DRY-RUN] ' } else { '' }

if (-not $DryRun -and -not (Test-Admin)) { throw "A lancer depuis un PowerShell ADMINISTRATEUR." }
$statePath = Join-Path $RxBackupDir 'install_state.json'
$state = $null
if (Test-Path $statePath) { $state = Get-Content $statePath -Raw | ConvertFrom-Json }
else { Write-Warning "Pas de sauvegarde ($statePath) : les cles d'endpoint ne seront PAS restaurees, seul le reste est retire." }

Write-Host "${tag}Desinstallation APO rxvoice"
$restore = @()
if ($state) {
    $fxKey = "HKEY_LOCAL_MACHINE\$($state.fx_key)"
    $fxBackup = Join-Path $RxBackupDir $state.fx_backup
    if (-not (Test-Path $fxBackup)) { throw "Export d'origine manquant : $fxBackup" }
    # 1) delete everything we touched, 2) restore their original values, 3) full original export
    $del = @($state.fx_values | ForEach-Object { @{ Name = $_.Name; Kind = 'Delete'; Value = $null } })
    $orig = @($state.fx_values | Where-Object { $_.Exists } | ForEach-Object { Restore-ValueEntry $_ })
    $restore += @{ Key = $fxKey; Values = $del + $orig }
    $dg = $state.disable_protected
    $restore += @{ Key = "HKEY_LOCAL_MACHINE\$AudioKey"; Values = @(Restore-ValueEntry $dg) }

    Write-Host "`n${tag}1. Endpoint $($state.endpoint) (sauvegarde du $($state.created)) :"
    Write-Host "   valeurs actuelles -> d'origine :"
    foreach ($e in $state.fx_values) {
        $c = Read-RegValue $state.fx_key $e.Name
        $now = if ($c.Exists) { @($c.Value) -join ' ' } else { '(absente)' }
        $was = if ($e.Exists) { @($e.Value) -join ' ' } else { '(absente)' }
        Write-Host "     $($e.Name) : $now -> $was"
    }
    Write-Host "   puis reg import `"$fxBackup`" (export complet d'origine)"
    $c = Read-RegValue $AudioKey 'DisableProtectedAudioDG'
    Write-Host ("${tag}2. DisableProtectedAudioDG : {0} -> {1}" -f $(if ($c.Exists) { $c.Value } else { '(absent)' }),
        $(if ($dg.Exists) { $dg.Value } else { '(supprime)' }))
}
$com = Get-ComRegSections '' -Delete
Write-Host "${tag}3. Suppression COM/APO :"; Show-RegSections $com
Write-Host "   Suppression de $RxInstallDir$(if (-not $KeepSettings) { " et $RxDataDir" })"
if (-not $NoRestart) { Write-Host "   Redemarrage audiosrv + AudioEndpointBuilder" }

if ($DryRun) { Write-Host "`n[DRY-RUN] Aucune modification effectuee."; return }

# Work from a temp copy: this script itself lives in the folder we delete.
$work = Join-Path $env:TEMP ("rxapo_uninstall_" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $work | Out-Null
& icacls.exe "$work" /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' | Out-Null

if ($state) {
    Write-Host "`n[1-2] Restauration du registre"
    $f1 = Join-Path $work 'restore_values.reg'
    Write-RegFile $f1 $restore
    $first = $state.fx_values | Select-Object -First 1
    Import-RegFile $f1 {
        $c = Read-RegValue $state.fx_key $first.Name
        ($c.Exists -eq [bool]$first.Exists)
    }
    $f2 = Join-Path $work 'FxProperties_original.reg'
    Copy-Item $fxBackup $f2
    Import-RegFile $f2 { $true }
    # verification
    $bad = 0
    foreach ($e in $state.fx_values) {
        $c = Read-RegValue $state.fx_key $e.Name
        $same = ($c.Exists -eq [bool]$e.Exists) -and (-not $e.Exists -or ((@($c.Value) -join '|') -eq (@($e.Value) -join '|')))
        if (-not $same) { $bad++; Write-Warning "valeur non restauree : $($e.Name)" }
    }
    if ($bad -eq 0) { Write-Host "    FxProperties restaure a l'identique." }
}

Write-Host "[3] Arret audio, suppression COM et fichiers"
if (-not $NoRestart) { Stop-Service -Name audiosrv -Force -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 500 }
$f3 = Join-Path $work 'com_delete.reg'
Write-RegFile $f3 $com
Import-RegFile $f3 { -not (Read-RegValue "SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\$RxClsid" 'Flags').Exists }
# keep a copy of the backup for the record
$keep = Join-Path $env:ProgramData ("rxvoice-apo-backup-" + (Get-Date -Format 'yyyyMMdd-HHmmss'))
if (Test-Path $RxBackupDir) { Copy-Item $RxBackupDir $keep -Recurse -Force; Write-Host "    copie de la sauvegarde : $keep" }
try { Remove-Item -Recurse -Force $RxInstallDir }
catch { Write-Warning "Suppression de $RxInstallDir incomplete ($($_.Exception.Message)) - DLL encore chargee ? relancer apres redemarrage." }
if (-not $KeepSettings -and (Test-Path $RxDataDir)) { Remove-Item -Recurse -Force $RxDataDir -ErrorAction SilentlyContinue }

if (-not $NoRestart) { Restart-AudioServices }
Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
Write-Host "`nDesinstalle."
