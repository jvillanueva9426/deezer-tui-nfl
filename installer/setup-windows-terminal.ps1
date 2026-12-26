<#
.SYNOPSIS
    Configures a dedicated transparent "Deezer TUI" profile in Windows Terminal
    without modifying the appearance of your regular terminal profiles.
#>
param(
    [int]$Opacity = 75,
    [string]$ExePath = "C:\Program Files\Deezer TUI\deezer-tui.exe",
    [string]$IconPath = ""
)

$ErrorActionPreference = "Stop"

if (-not $IconPath) {
    $installedIcon = "C:\Program Files\Deezer TUI\deezer-tui.ico"
    $repoIcon = Join-Path $PSScriptRoot "deezer-tui.ico"
    if (Test-Path $installedIcon) {
        $IconPath = $installedIcon
    } elseif (Test-Path $repoIcon) {
        $IconPath = $repoIcon
    }
}

# 1. Update Windows Terminal settings.json (adds Dark Glass scheme + Deezer TUI profile only)
$wtSettings = Get-ChildItem "$env:LOCALAPPDATA\Packages\Microsoft.WindowsTerminal*\LocalState\settings.json" -ErrorAction SilentlyContinue | Select-Object -First 1
if ($wtSettings) {
    $json = Get-Content $wtSettings.FullName -Raw | ConvertFrom-Json

    $scheme = [PSCustomObject][ordered]@{
        name                = "Dark Glass"
        background          = "#0A0A0F"
        foreground          = "#FFFFFF"
        cursorColor         = "#FFFFFF"
        selectionBackground = "#3A3F58"
        black               = "#1A1B26"
        red                 = "#FF5C70"
        green               = "#50FA7B"
        yellow              = "#FFE066"
        blue                = "#66B2FF"
        purple              = "#D580FF"
        cyan                = "#5CE1E6"
        white               = "#F0F0F5"
        brightBlack         = "#9AA5CE"
        brightRed           = "#FF7A8A"
        brightGreen         = "#7CFF9B"
        brightYellow        = "#FFF08A"
        brightBlue          = "#8AC6FF"
        brightPurple        = "#E4A8FF"
        brightCyan          = "#8AEFF5"
        brightWhite         = "#FFFFFF"
    }

    $existingSchemes = @($json.schemes | Where-Object { $_.name -ne "Dark Glass" })
    $json.schemes = @($existingSchemes + $scheme)

    $deezerGuid = "{d3e2e700-7010-4b88-9f1a-000000000001}"
    $profileObj = [ordered]@{
        guid        = $deezerGuid
        name        = "Deezer TUI"
        commandline = "`"$ExePath`""
        colorScheme = "Dark Glass"
        opacity     = $Opacity
        useAcrylic  = $true
        hidden      = $false
    }
    if ($IconPath) {
        $profileObj["icon"] = $IconPath
    }

    $existingProfiles = @($json.profiles.list | Where-Object { $_.guid -ne $deezerGuid -and $_.name -ne "Deezer TUI" })
    $json.profiles.list = @($existingProfiles + [PSCustomObject]$profileObj)

    $out = $json | ConvertTo-Json -Depth 10
    [System.IO.File]::WriteAllText($wtSettings.FullName, $out, (New-Object System.Text.UTF8Encoding($false)))
    Write-Host "Updated Windows Terminal profile: Deezer TUI (opacity=$Opacity, scheme=Dark Glass)"
} else {
    Write-Warning "Windows Terminal settings.json not found. Skipping terminal profile setup."
}

# 2. Ensure Deezer TUI config has bg_transparency = 100
$cfgDir = Join-Path $env:APPDATA "deezer-tui\deezer-tui\config"
$cfgPath = Join-Path $cfgDir "config.json"
if (Test-Path $cfgPath) {
    $cfg = Get-Content $cfgPath -Raw | ConvertFrom-Json
    $cfg | Add-Member -NotePropertyName "bg_transparency" -NotePropertyValue 100 -Force
    [System.IO.File]::WriteAllText($cfgPath, ($cfg | ConvertTo-Json -Depth 10), (New-Object System.Text.UTF8Encoding($false)))
    Write-Host "Enabled bg_transparency = 100 in $cfgPath"
}

# 3. Point Desktop / Start Menu shortcuts to wt.exe -p "Deezer TUI"
$wtExe = (Get-Command wt.exe -ErrorAction SilentlyContinue).Source
if (-not $wtExe) {
    $candidate = Join-Path $env:LOCALAPPDATA "Microsoft\WindowsApps\wt.exe"
    if (Test-Path $candidate) { $wtExe = $candidate }
}

if ($wtExe) {
    $wsh = New-Object -ComObject WScript.Shell
    $shortcutPaths = @(
        (Join-Path $env:PUBLIC "Desktop\Deezer TUI.lnk"),
        (Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\Deezer TUI.lnk")
    )
    foreach ($lnk in $shortcutPaths) {
        try {
            $sc = $wsh.CreateShortcut($lnk)
            $sc.TargetPath = $wtExe
            $sc.Arguments = '-p "Deezer TUI"'
            if ($IconPath) {
                $sc.IconLocation = "$IconPath,0"
            }
            $sc.Save()
            Write-Host "Updated shortcut: $lnk"
        } catch {
            Write-Warning "Could not update shortcut ${lnk}: $($_.Exception.Message)"
        }
    }
}
