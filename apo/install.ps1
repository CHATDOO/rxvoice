<#
.SYNOPSIS
  Installe l'APO rxvoice sur le micro (MFX par defaut, SFX en secours). A lancer en ADMINISTRATEUR.

.DESCRIPTION
  1. copie rxvoice_apo.dll + rxapo-ctl.exe dans C:\Program Files\rxvoice-apo\
  2. cree C:\ProgramData\rxvoice-apo (settings.txt, ecriture Utilisateurs + LOCAL SERVICE)
  3. enregistre la classe COM (HKLM\SOFTWARE\Classes\CLSID) et l'APO (HKLM\SOFTWARE\Classes\AudioEngine\AudioProcessingObjects)
  4. sauvegarde HKLM\...\MMDevices\Audio\Capture\{endpoint}\FxProperties (export .reg complet + etat JSON)
     dans C:\Program Files\rxvoice-apo\backup\ (dossier reserve aux administrateurs) ; seulement a la 1re installation
  5. ecrit les cles FX de l'endpoint (MFX ou SFX = notre CLSID, mode DEFAULT, "ameliorations audio" activees)
     via reg import ; si l'ACL de MMDevices refuse, import unique en SYSTEM par tache planifiee temporaire
  6. HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Audio\DisableProtectedAudioDG = 1 (comme Equalizer APO)
  7. redemarre audiosrv + AudioEndpointBuilder

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File install.ps1 -DryRun
  powershell -ExecutionPolicy Bypass -File install.ps1
  powershell -ExecutionPolicy Bypass -File install.ps1 -Slot SFX            # secours si MFX ne se charge pas
  powershell -ExecutionPolicy Bypass -File install.ps1 -ExportReg .\out     # genere les .reg, ne touche a rien
#>
[CmdletBinding()]
param(
    [string]$EndpointId = '{0.0.1.00000000}.{6429be08-faba-4993-b188-75feaddeaab8}',
    [ValidateSet('MFX', 'SFX')][string]$Slot = 'MFX',
    [switch]$RemoveVendorFx,      # retire aussi l'APO constructeur (Logitech Blue VO!CE) de la chaine (sauvegarde)
    [switch]$DryRun,
    [string]$ExportReg,           # dossier : ecrit com_registration.reg + endpoint_changes.reg, sans rien modifier
    [switch]$NoRestart,
    [string]$SourceDir = ''        # defaut : .\bin a cote du script
)
$ErrorActionPreference = 'Stop'
if (-not $SourceDir) { $SourceDir = Join-Path $PSScriptRoot 'bin' }
. (Join-Path $PSScriptRoot 'rxapo_common.ps1')

if ($ExportReg) { $DryRun = $true }
$guid = Get-EndpointGuid $EndpointId
$fxSub = "$MMDevCapture\$guid\FxProperties"
$fxKey = "HKEY_LOCAL_MACHINE\$fxSub"
$dllDest = Join-Path $RxInstallDir 'rxvoice_apo.dll'
$tag = if ($DryRun) { '[DRY-RUN] ' } else { '' }

Write-Host "${tag}Installation APO rxvoice - endpoint $guid, emplacement $Slot"
if (-not $DryRun -and -not (Test-Admin)) { throw "A lancer depuis un PowerShell ADMINISTRATEUR." }
if (-not (Test-Path "HKLM:\$MMDevCapture\$guid")) { throw "Endpoint de capture introuvable : HKLM\$MMDevCapture\$guid" }
foreach ($f in $RxFiles) {
    if (-not (Test-Path (Join-Path $SourceDir $f))) { throw "Fichier manquant : $SourceDir\$f (lancer build.cmd)" }
}

# ---- plan des changements de l'endpoint ----------------------------------
$names = New-Object System.Collections.Generic.List[string]
$set = @()
if ($Slot -eq 'MFX') {
    $set += @{ Name = $K_MFX;       Kind = 'String';      Value = $RxClsid }
    $set += @{ Name = $K_MFX_MODES; Kind = 'MultiString'; Value = @($MODE_DEFAULT) }
} else {
    $set += @{ Name = $K_SFX;       Kind = 'String';      Value = $RxClsid }
    $set += @{ Name = $K_LFX;       Kind = 'String';      Value = $RxClsid }
    $set += @{ Name = $K_SFX_MODES; Kind = 'MultiString'; Value = @($MODE_DEFAULT) }
}
# Settings > Son > micro > "Ameliorations audio" : sans ca audiodg ne charge aucun APO
$set += @{ Name = $K_DISABLE_SYSFX; Kind = 'DWord'; Value = 0 }
# changement d'emplacement (MFX <-> SFX) : rendre a l'autre emplacement sa valeur d'origine
$prevState = $null
$statePathPrev = Join-Path $RxBackupDir 'install_state.json'
if (Test-Path $statePathPrev) { $prevState = Get-Content $statePathPrev -Raw | ConvertFrom-Json }
$other = if ($Slot -eq 'MFX') { @($K_SFX, $K_LFX, $K_SFX_MODES) } else { @($K_MFX, $K_MFX_MODES) }
$otherIsOurs = @($other | Where-Object { (Read-RegValue $fxSub $_).Value -eq $RxClsid }).Count -gt 0
if ($otherIsOurs) {
    foreach ($n in $other) {
        $orig = if ($prevState) { $prevState.fx_values | Where-Object { $_.Name -eq $n } | Select-Object -First 1 } else { $null }
        if ($orig) { $set += (Restore-ValueEntry $orig) }
        elseif (-not $prevState) { $set += @{ Name = $n; Kind = 'Delete'; Value = $null } }
    }
}
if ($RemoveVendorFx) {
    foreach ($n in @($K_LFX, $K_SFX, $K_EFX, $K_EFX_MODES, $K_GFX, $K_MFX)) {
        if (-not ($set | Where-Object { $_.Name -eq $n })) { $set += @{ Name = $n; Kind = 'Delete'; Value = $null } }
    }
}
foreach ($v in $set) { $names.Add($v.Name) }

$current = @{}
foreach ($n in $names) { $current[$n] = Read-RegValue $fxSub $n }
$dgCur = Read-RegValue $AudioKey 'DisableProtectedAudioDG'

Write-Host "`nEtat actuel de FxProperties (valeurs concernees) :"
foreach ($n in $names) {
    $c = $current[$n]
    if ($c.Exists) { Write-Host ("    {0} [{1}] = {2}" -f $n, $c.Kind, (@($c.Value) -join ' ')) } else { Write-Host "    $n (absente)" }
}
$vendor = Read-RegValue $fxSub $K_EFX
if ($vendor.Exists -and $vendor.Value -ne $RxClsid -and -not $RemoveVendorFx) {
    Write-Host "  NOTE : un APO constructeur reste en EFX ($($vendor.Value)) - il passe avant rxvoice. -RemoveVendorFx pour le retirer."
}

$comSections = Get-ComRegSections $dllDest
$fxSections = @(@{ Key = $fxKey; Values = $set })
$dgSections = @(@{ Key = "HKEY_LOCAL_MACHINE\$AudioKey"; Values = @(@{ Name = 'DisableProtectedAudioDG'; Kind = 'DWord'; Value = 1 }) })

if ($ExportReg) {
    Write-RegFile (Join-Path $ExportReg 'com_registration.reg') $comSections
    Write-RegFile (Join-Path $ExportReg 'endpoint_changes.reg') ($fxSections + $dgSections)
    Write-Host "`n.reg generes dans $ExportReg (rien n'a ete modifie)."
}

Write-Host "`n${tag}Changements :"
Write-Host "  1. Copier $($RxFiles -join ', ') -> $RxInstallDir"
Write-Host "  2. Creer $RxDataDir (Modifier : Utilisateurs, LOCAL SERVICE)"
Write-Host "  3. Enregistrement COM / APO :"; Show-RegSections $comSections
$haveBackup = Test-Path (Join-Path $RxBackupDir 'install_state.json')
if ($haveBackup) { Write-Host "  4. Sauvegarde : deja presente dans $RxBackupDir (1re installation), conservee" }
else { Write-Host "  4. Sauvegarde : reg export `"$fxKey`" -> $RxBackupDir\FxProperties_original.reg + install_state.json" }
Write-Host "  5. Endpoint :"; Show-RegSections $fxSections
Write-Host ("  6. DisableProtectedAudioDG : actuel = {0} -> 1" -f $(if ($dgCur.Exists) { $dgCur.Value } else { '(absent)' }))
Show-RegSections $dgSections
if ($NoRestart) { Write-Host "  7. (pas de redemarrage audio : -NoRestart)" } else { Write-Host "  7. Redemarrer audiosrv + AudioEndpointBuilder" }

if ($DryRun) { Write-Host "`n[DRY-RUN] Aucune modification effectuee."; return }

# ---- execution ------------------------------------------------------------
$stopped = $false
if ((Test-Path $dllDest) -and -not $NoRestart) {
    Write-Host "`nArret de audiosrv (la DLL deja installee est chargee par audiodg)..."
    Stop-Service -Name audiosrv -Force; $stopped = $true
    Start-Sleep -Milliseconds 500
}

Write-Host "`n[1] Copie des fichiers"
New-Item -ItemType Directory -Force $RxInstallDir | Out-Null
foreach ($f in $RxFiles) { Copy-Item (Join-Path $SourceDir $f) $RxInstallDir -Force }
Copy-Item (Join-Path $PSScriptRoot 'uninstall.ps1'), (Join-Path $PSScriptRoot 'rxapo_common.ps1') $RxInstallDir -Force

Write-Host "[2] Dossier de donnees"
New-Item -ItemType Directory -Force $RxDataDir | Out-Null
& icacls.exe "$RxDataDir" /grant '*S-1-5-19:(OI)(CI)M' '*S-1-5-32-545:(OI)(CI)M' | Out-Null

Write-Host "[4] Sauvegarde"
New-Item -ItemType Directory -Force $RxBackupDir | Out-Null
if (-not $haveBackup) {
    $fxBackup = Join-Path $RxBackupDir 'FxProperties_original.reg'
    & "$env:SystemRoot\System32\reg.exe" export "$fxKey" "$fxBackup" /y | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "reg export de FxProperties echoue" }
    $state = [ordered]@{
        created            = (Get-Date).ToString('s')
        endpoint           = $guid
        fx_key             = $fxSub
        fx_backup          = 'FxProperties_original.reg'
        fx_values          = @($names | ForEach-Object { $current[$_] })
        disable_protected  = $dgCur
    }
    $state | ConvertTo-Json -Depth 5 | Set-Content -Encoding UTF8 (Join-Path $RxBackupDir 'install_state.json')
    # copie de consultation a cote des scripts (l'uninstall n'utilise QUE celle de Program Files)
    $mirror = Join-Path $PSScriptRoot 'backup'
    New-Item -ItemType Directory -Force $mirror | Out-Null
    Copy-Item (Join-Path $RxBackupDir '*') $mirror -Force
    Write-Host "    $fxBackup"
} else {
    # reinstallation (ex. apres une mise a jour Windows/pilote) : on ajoute au JSON les noms
    # nouvellement touches (ex. passage MFX -> SFX) avec leur valeur d'origine actuelle
    $statePath = Join-Path $RxBackupDir 'install_state.json'
    $state = Get-Content $statePath -Raw | ConvertFrom-Json
    $known = @($state.fx_values | ForEach-Object { $_.Name })
    $added = @($names | Where-Object { $known -notcontains $_ } | ForEach-Object { $current[$_] })
    if ($added.Count) {
        $state.fx_values = @($state.fx_values) + $added
        $state | ConvertTo-Json -Depth 5 | Set-Content -Encoding UTF8 $statePath
    }
}

Write-Host "[3] Enregistrement COM"
$comFile = Join-Path $RxBackupDir 'com_registration.reg'
Write-RegFile $comFile $comSections
Import-RegFile $comFile { (Read-RegValue "SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\$RxClsid" 'Flags').Exists }

Write-Host "[5] Endpoint"
$fxFile = Join-Path $RxBackupDir 'endpoint_apply.reg'
Write-RegFile $fxFile $fxSections
$slotName = if ($Slot -eq 'MFX') { $K_MFX } else { $K_SFX }
Import-RegFile $fxFile { (Read-RegValue $fxSub $slotName).Value -eq $RxClsid }

Write-Host "[6] DisableProtectedAudioDG"
$dgFile = Join-Path $RxBackupDir 'audiodg_apply.reg'
Write-RegFile $dgFile $dgSections
Import-RegFile $dgFile { (Read-RegValue $AudioKey 'DisableProtectedAudioDG').Value -eq 1 }

if (-not $NoRestart) { Write-Host "[7]"; Restart-AudioServices }
elseif ($stopped) { Start-Service audiosrv }

Write-Host "`nInstalle. Ouvrir un flux micro (Discord, OBS, ou Parametres > Son > Tester le micro) puis :"
Write-Host "  & `"$RxInstallDir\rxapo-ctl.exe`" status"
Write-Host "Si 'APO : non charge' alors que le micro est utilise : relancer avec -Slot SFX."
