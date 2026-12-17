# rxapo_common.ps1 - shared definitions for install.ps1 / uninstall.ps1 (dot-sourced).
# Compatible Windows PowerShell 5.1.

$RxClsid        = '{9D47ECE5-1D24-4C2C-9B6C-A3AACB6FC62A}'
$RxFriendly     = 'rxvoice APO'
$RxCopyright    = 'Copyright (c) 2026 rxvoice (MIT OR Apache-2.0)'
$RxIidApo       = '{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}'   # IAudioProcessingObject
# APO_FLAG_INPLACE | SAMPLESPERFRAME_MUST_MATCH | FRAMESPERSECOND_MUST_MATCH | BITSPERSAMPLE_MUST_MATCH
$RxFlags        = 0x0000000F
$RxInstallDir   = Join-Path $env:ProgramFiles 'rxvoice-apo'
$RxBackupDir    = Join-Path $RxInstallDir 'backup'          # admin-only (Program Files ACL)
$RxDataDir      = Join-Path $env:ProgramData 'rxvoice-apo'  # settings.txt, shm fallback
$RxFiles        = @('rxvoice_apo.dll', 'rxapo-ctl.exe')

$MMDevCapture   = 'SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture'
$AudioKey       = 'SOFTWARE\Microsoft\Windows\CurrentVersion\Audio'

$FX  = '{d04e05a6-594b-4fb6-a80d-01af5eed7d1d}'   # PKEY_FX_*
$MOD = '{d3993a3f-99c2-4402-b5ec-a92a0367664b}'   # PKEY_xFX_ProcessingModes_Supported_For_Streaming
$K_LFX        = "$FX,1"   # PKEY_FX_PreMixEffectClsid  (legacy LFX = SFX)
$K_GFX        = "$FX,2"   # PKEY_FX_PostMixEffectClsid (legacy GFX = MFX)
$K_SFX        = "$FX,5"   # PKEY_FX_StreamEffectClsid
$K_MFX        = "$FX,6"   # PKEY_FX_ModeEffectClsid
$K_EFX        = "$FX,7"   # PKEY_FX_EndpointEffectClsid
$K_SFX_MODES  = "$MOD,5"
$K_MFX_MODES  = "$MOD,6"
$K_EFX_MODES  = "$MOD,7"
$K_DISABLE_SYSFX = '{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5'  # PKEY_AudioEndpoint_Disable_SysFx (Settings > "Ameliorations audio")
$MODE_DEFAULT = '{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}'       # AUDIO_SIGNALPROCESSINGMODE_DEFAULT

function Get-EndpointGuid([string]$id) {
    # accepts '{0.0.1.00000000}.{guid}' or '{guid}'
    if ($id -match '\{([0-9a-fA-F-]{36})\}\s*$') { return '{' + $Matches[1].ToLower() + '}' }
    throw "Identifiant d'endpoint invalide : $id"
}

function Test-Admin {
    $p = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
    return $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

# ---- .reg encoding --------------------------------------------------------

function ConvertTo-RegString([string]$s) { '"' + ($s -replace '\\', '\\' -replace '"', '\"') + '"' }

function ConvertTo-RegHex([byte[]]$bytes, [string]$prefix) {
    $parts = $bytes | ForEach-Object { '{0:x2}' -f $_ }
    return $prefix + ($parts -join ',')
}

# one line of a .reg value. $kind: String, ExpandString, MultiString, DWord, QWord, Binary, Delete
function Format-RegValue([string]$name, [string]$kind, $value) {
    $n = if ($name -eq '') { '@' } else { ConvertTo-RegString $name }
    switch ($kind) {
        'Delete'       { return "$n=-" }
        'String'       { return "$n=" + (ConvertTo-RegString ([string]$value)) }
        'DWord'        { return "$n=dword:" + ('{0:x8}' -f ([uint32]([int64]$value -band [int64]4294967295))) }
        'QWord'        { return "$n=" + (ConvertTo-RegHex ([BitConverter]::GetBytes([int64]$value)) 'hex(b):') }
        'ExpandString' { return "$n=" + (ConvertTo-RegHex ([Text.Encoding]::Unicode.GetBytes([string]$value + "`0")) 'hex(2):') }
        'MultiString'  {
            $joined = (@($value) -join "`0") + "`0`0"
            return "$n=" + (ConvertTo-RegHex ([Text.Encoding]::Unicode.GetBytes($joined)) 'hex(7):')
        }
        'Binary'       { return "$n=" + (ConvertTo-RegHex ([byte[]]$value) 'hex:') }
        default        { throw "type registre non gere : $kind" }
    }
}

# $sections: ordered list of @{ Key = 'HKEY_LOCAL_MACHINE\...'; Values = @( @{Name;Kind;Value} ) ; DeleteKey = $false }
function Write-RegFile([string]$path, $sections) {
    $sb = New-Object Text.StringBuilder
    [void]$sb.Append("Windows Registry Editor Version 5.00`r`n")
    foreach ($s in $sections) {
        [void]$sb.Append("`r`n")
        if ($s.DeleteKey) { [void]$sb.Append("[-$($s.Key)]`r`n"); continue }
        [void]$sb.Append("[$($s.Key)]`r`n")
        foreach ($v in $s.Values) { [void]$sb.Append((Format-RegValue $v.Name $v.Kind $v.Value) + "`r`n") }
    }
    $dir = Split-Path -Parent $path
    if ($dir -and -not (Test-Path $dir)) { New-Item -ItemType Directory -Force $dir | Out-Null }
    [IO.File]::WriteAllText($path, $sb.ToString(), [Text.Encoding]::Unicode)  # UTF-16LE + BOM, like regedit
}

function Show-RegSections($sections) {
    foreach ($s in $sections) {
        if ($s.DeleteKey) { Write-Host "    SUPPRIMER CLE  $($s.Key)"; continue }
        Write-Host "    [$($s.Key)]"
        foreach ($v in $s.Values) { Write-Host ("      " + (Format-RegValue $v.Name $v.Kind $v.Value)) }
    }
}

# ---- COM / APO registration ----------------------------------------------

function Get-ComRegSections([string]$dllPath, [switch]$Delete) {
    $clsKey = "HKEY_LOCAL_MACHINE\SOFTWARE\Classes\CLSID\$RxClsid"
    $apoKey = "HKEY_LOCAL_MACHINE\SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\$RxClsid"
    if ($Delete) {
        return @(@{ Key = $clsKey; DeleteKey = $true }, @{ Key = $apoKey; DeleteKey = $true })
    }
    return @(
        @{ Key = $clsKey; Values = @(@{ Name = ''; Kind = 'String'; Value = $RxFriendly }) },
        @{ Key = "$clsKey\InprocServer32"; Values = @(
            @{ Name = ''; Kind = 'String'; Value = $dllPath },
            @{ Name = 'ThreadingModel'; Kind = 'String'; Value = 'Both' }) },
        @{ Key = $apoKey; Values = @(
            @{ Name = 'FriendlyName';         Kind = 'String'; Value = $RxFriendly },
            @{ Name = 'Copyright';            Kind = 'String'; Value = $RxCopyright },
            @{ Name = 'MajorVersion';         Kind = 'DWord';  Value = 1 },
            @{ Name = 'MinorVersion';         Kind = 'DWord';  Value = 0 },
            @{ Name = 'Flags';                Kind = 'DWord';  Value = $RxFlags },
            @{ Name = 'MinInputConnections';  Kind = 'DWord';  Value = 1 },
            @{ Name = 'MaxInputConnections';  Kind = 'DWord';  Value = 1 },
            @{ Name = 'MinOutputConnections'; Kind = 'DWord';  Value = 1 },
            @{ Name = 'MaxOutputConnections'; Kind = 'DWord';  Value = 1 },
            @{ Name = 'MaxInstances';         Kind = 'DWord';  Value = [int64]4294967295 },
            @{ Name = 'NumAPOInterfaces';     Kind = 'DWord';  Value = 1 },
            @{ Name = 'APOInterface0';        Kind = 'String'; Value = $RxIidApo }) }
    )
}

# ---- registry reading -----------------------------------------------------

function Read-RegValue([string]$subKey, [string]$name) {
    $k = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($subKey, $false)
    if ($null -eq $k) { return @{ Name = $name; Exists = $false } }
    try {
        if ($k.GetValueNames() -notcontains $name) { return @{ Name = $name; Exists = $false } }
        $kind = $k.GetValueKind($name).ToString()
        $val = $k.GetValue($name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if ($kind -eq 'Binary') { $val = [Convert]::ToBase64String([byte[]]$val) }
        return @{ Name = $name; Exists = $true; Kind = $kind; Value = $val }
    } finally { $k.Close() }
}

function Restore-ValueEntry($e) {
    # state entry -> .reg value (Delete if it did not exist)
    if (-not $e.Exists) { return @{ Name = $e.Name; Kind = 'Delete'; Value = $null } }
    $v = $e.Value
    if ($e.Kind -eq 'Binary') { $v = [Convert]::FromBase64String($v) }
    if ($e.Kind -eq 'MultiString') { $v = @($v) }
    return @{ Name = $e.Name; Kind = $e.Kind; Value = $v }
}

# ---- applying .reg files --------------------------------------------------

# Imports a .reg file as the current admin; if MMDevices ACLs refuse it, runs
# the same import once as SYSTEM through a temporary scheduled task (no ACL or
# ownership change on the keys). $file must live in an admin-only folder.
function Import-RegFile([string]$file, [scriptblock]$verify) {
    # reg.exe ecrit son message de SUCCES sur stderr : sous PowerShell 5.1 avec ErrorActionPreference=Stop,
    # ca devient une erreur bloquante ("ERREUR : L'operation a reussi"). On passe par cmd pour l'avaler.
    & "$env:SystemRoot\System32\cmd.exe" /d /c "`"$env:SystemRoot\System32\reg.exe`" import `"$file`" >nul 2>&1"
    if ($LASTEXITCODE -eq 0 -and (& $verify)) { Write-Host "    reg import OK (administrateur)"; return }
    Write-Host "    reg import refuse en administrateur -> import unique en SYSTEM (tache planifiee temporaire)"
    $task = 'rxvoice-apo-regimport'
    $act = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\reg.exe" -Argument "import `"$file`""
    $pri = New-ScheduledTaskPrincipal -UserId 'NT AUTHORITY\SYSTEM' -LogonType ServiceAccount -RunLevel Highest
    Register-ScheduledTask -TaskName $task -Action $act -Principal $pri -Force | Out-Null
    try {
        Start-ScheduledTask -TaskName $task
        $t0 = Get-Date
        do { Start-Sleep -Milliseconds 300; $st = (Get-ScheduledTask -TaskName $task).State }
        while ($st -eq 'Running' -and ((Get-Date) - $t0).TotalSeconds -lt 30)
        $res = (Get-ScheduledTaskInfo -TaskName $task).LastTaskResult
    } finally { Unregister-ScheduledTask -TaskName $task -Confirm:$false }
    if ($res -ne 0 -or -not (& $verify)) { throw "import du registre echoue (SYSTEM, code $res) : $file" }
    Write-Host "    reg import OK (SYSTEM)"
}

function Restart-AudioServices {
    Write-Host "  Redemarrage de Windows Audio (audiosrv) et AudioEndpointBuilder..."
    Stop-Service -Name audiosrv -Force -ErrorAction SilentlyContinue
    Restart-Service -Name AudioEndpointBuilder -Force
    Start-Service -Name audiosrv
    Write-Host "  Services audio redemarres."
}
