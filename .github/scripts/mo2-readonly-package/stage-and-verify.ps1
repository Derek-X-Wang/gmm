[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$StageDir,
    [Parameter(Mandatory = $true)]
    [string]$ExpectedSha,
    [string]$RunUrl = ""
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$LF = [string][char]10
$CRLF = [string]::Concat([char]13, [char]10)

$RepoRoot = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))

# Pinned canonical Git blob SHA-1 and SHA-256 digests of every reviewed source
# and package asset. Any unreviewed change refuses the build before compiling.
$PinnedFiles = @(
    @{
        Path   = "src-tauri/examples/mo2_readonly.rs"
        Blob   = "f7c145cfb5f669efd7d71e2dfb06ef1c1fe0a7c3"
        Sha256 = "9a7c48271d55cbff93f343ac357cbe8e50646dfb0cc45a0db167bc76dcedc993"
    }
    @{
        Path   = "src-tauri/src/mo2_source/mod.rs"
        Blob   = "3f686c8030346b530388d44e6b0d5f85206ee374"
        Sha256 = "741bb30a64a015a94ed56f14cfb6db5b5c339ea990c393d3815123c00e1de75b"
    }
    @{
        Path   = "src-tauri/src/mo2_source/read.rs"
        Blob   = "591345fe63915316d5ebca9df14ccd4d30e95b62"
        Sha256 = "dfbf8bbf18ed6a03075273b0ff2e1f725bd5dd6d20cdbcd51545d549cf717af8"
    }
    @{
        Path   = "LICENSE"
        Blob   = "53d1f3d01864c35841739c55aeba9700657627b7"
        Sha256 = "e57f1c320b8cf8798a7d2ff83a6f9e06a33a03585f6e065fea97f1d86db84052"
    }
    @{
        Path   = "src-tauri/crates/mo2-readonly-package/Cargo.toml"
        Blob   = "c1363999aa6672c42c19edbe28b927a362d852c7"
        Sha256 = "94194dfca9c8f78f670e312751149c1a6ac16e22fe4cd6a13454ca575b419300"
    }
    @{
        Path   = ".github/scripts/mo2-readonly-package/run-mo2-readonly.cmd"
        Blob   = "d5069151cb3624c6416ee604ebc6cf5a059f2f8c"
        Sha256 = "ce635467836d530b986692728a4b486a6bb45cb5711e0e2147f5b842a439a35c"
    }
    @{
        Path   = ".github/scripts/mo2-readonly-package/run-mo2-readonly.ps1"
        Blob   = "aff8f79d32095486969673787fe142b6dd193edb"
        Sha256 = "2bd4c433354dfc244f57338f78658378da577b0c4dda897f5817f9212ef6bc90"
    }
    @{
        Path   = ".github/scripts/mo2-readonly-package/README.txt"
        Blob   = "6238a565edd92ee020772ae4391cbfcc3d09a4d6"
        Sha256 = "5404f6c3983e220aa02d5ba261d73995246e8f6a5a6b90c515f2e5cdeb47011b"
    }
)

$PinnedLockEntries = @(
    @{
        Name     = "windows-sys"
        Version  = "0.59.0"
        Checksum = "1e38bc4d79ed67fd075bcc251a1c39b32a1776bbe92e5bef1f0bf1f8c531853b"
    }
    @{
        Name     = "windows-targets"
        Version  = "0.52.6"
        Checksum = "9b724f72796e036ab90c1021d4780d4d3d648aca59e491e6b98e725b84e99973"
    }
    @{
        Name     = "windows_x86_64_msvc"
        Version  = "0.52.6"
        Checksum = "589f6da84c646204747d1270a2a5661ea66ed1cced2631d546fdfb155959f9ec"
    }
)

function Get-GitBlobSha256 {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Repo,
        [Parameter(Mandatory = $true)]
        [string]$ObjectSpec
    )

    $process = [System.Diagnostics.Process]::new()
    $hasher = [System.Security.Cryptography.SHA256]::Create()
    try {
        $process.StartInfo.FileName = "git"
        $process.StartInfo.Arguments = (@("-C", $Repo, "cat-file", "blob", $ObjectSpec) | ForEach-Object { ConvertTo-Win32Arg -Value $_ }) -join " "
        $process.StartInfo.UseShellExecute = $false
        $process.StartInfo.RedirectStandardOutput = $true
        $process.StartInfo.RedirectStandardError = $true
        $null = $process.Start()
        $stderrTask = $process.StandardError.ReadToEndAsync()
        $hashBytes = $hasher.ComputeHash($process.StandardOutput.BaseStream)
        $process.WaitForExit()
        $stderr = $stderrTask.GetAwaiter().GetResult()
        if ($process.ExitCode -ne 0) {
            throw "git cat-file blob $ObjectSpec failed ($($process.ExitCode)): $stderr"
        }
        return ([System.BitConverter]::ToString($hashBytes) -replace '-', '').ToLowerInvariant()
    }
    finally {
        $hasher.Dispose()
        $process.Dispose()
    }
}

function ConvertTo-Win32Arg {
    param(
        [Parameter(Mandatory = $true)]
        [AllowEmptyString()]
        [string]$Value
    )

    $sb = [System.Text.StringBuilder]::new()
    $null = $sb.Append('"')
    $backslashes = 0
    for ($i = 0; $i -lt $Value.Length; $i++) {
        $ch = $Value[$i]
        if ($ch -eq '\') {
            $backslashes++
        } elseif ($ch -eq '"') {
            $null = $sb.Append('\', ($backslashes * 2) + 1)
            $null = $sb.Append('"')
            $backslashes = 0
        } else {
            if ($backslashes -gt 0) {
                $null = $sb.Append('\', $backslashes)
                $backslashes = 0
            }
            $null = $sb.Append($ch)
        }
    }
    if ($backslashes -gt 0) {
        $null = $sb.Append('\', $backslashes * 2)
    }
    $null = $sb.Append('"')
    return $sb.ToString()
}

function Invoke-IsolatedProcess {
    param(
        [Parameter(Mandatory = $true)]
        [string]$FileName,
        [string[]]$ArgList = @(),
        [string]$RawArguments,
        [string]$WorkingDirectory,
        [string]$StdinText
    )

    $hasStdin = $PSBoundParameters.ContainsKey("StdinText")
    $hasRawArgs = $PSBoundParameters.ContainsKey("RawArguments")
    $utf8NoBom = [System.Text.UTF8Encoding]::new($false)
    $process = [System.Diagnostics.Process]::new()
    try {
        $process.StartInfo.FileName = $FileName
        if ($hasRawArgs) {
            $process.StartInfo.Arguments = $RawArguments
        } else {
            $process.StartInfo.Arguments = (@($ArgList) | ForEach-Object { ConvertTo-Win32Arg -Value $_ }) -join " "
        }
        if (-not [string]::IsNullOrEmpty($WorkingDirectory)) {
            $process.StartInfo.WorkingDirectory = $WorkingDirectory
        }
        $process.StartInfo.UseShellExecute = $false
        $process.StartInfo.CreateNoWindow = $true
        $process.StartInfo.RedirectStandardInput = $hasStdin
        $process.StartInfo.RedirectStandardOutput = $true
        $process.StartInfo.RedirectStandardError = $true
        $process.StartInfo.StandardOutputEncoding = $utf8NoBom
        $process.StartInfo.StandardErrorEncoding = $utf8NoBom
        $process.StartInfo.Environment["PATH"] = [Environment]::SystemDirectory + ";" + $env:SystemRoot
        $null = $process.Start()
        if ($hasStdin) {
            $process.StandardInput.Write($StdinText)
            $process.StandardInput.Close()
        }
        $stdoutTask = $process.StandardOutput.ReadToEndAsync()
        $stderrTask = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit(30000)) {
            $process.Kill($true)
            $null = $process.WaitForExit(5000)
            throw "process timed out: $FileName"
        }
        return @{
            ExitCode = $process.ExitCode
            Stdout   = $stdoutTask.GetAwaiter().GetResult()
            Stderr   = $stderrTask.GetAwaiter().GetResult()
        }
    }
    finally {
        $process.Dispose()
    }
}

function Get-TreeSnapshot {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Root
    )

    $entries = [System.Collections.Generic.List[string]]::new()
    $items = @(Get-ChildItem -LiteralPath $Root -Recurse -Force | Sort-Object FullName)
    foreach ($item in $items) {
        $rel = $item.FullName.Substring($Root.Length).TrimStart('\')
        if ($item.PSIsContainer) {
            $entries.Add("D|$rel")
        } else {
            $hash = (Get-FileHash -LiteralPath $item.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
            $entries.Add("F|$rel|$($item.Length)|$hash")
        }
    }
    return ($entries -join $LF)
}

function Assert-Equal {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Label,
        $Actual,
        $Expected
    )

    if ($Actual -cne $Expected) {
        throw "Assertion failed ($Label): expected '$Expected', got '$Actual'"
    }
}

function Get-ExactDiskPath {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path
    )

    $current = [System.IO.Path]::GetFullPath($Path).TrimEnd('\')
    $root = [System.IO.Path]::GetPathRoot($current)
    $parts = [System.Collections.Generic.List[string]]::new()
    while ($current.Length -gt $root.Length) {
        $parent = Split-Path -Parent $current
        $leaf = Split-Path -Leaf $current
        $match = @(Get-ChildItem -LiteralPath $parent -Force | Where-Object { $_.Name -ieq $leaf })
        if ($match.Count -ne 1) {
            throw "Could not resolve exact disk spelling for $current"
        }
        $parts.Add($match[0].Name)
        $current = $parent.TrimEnd('\')
        if ($current.Length -eq 2 -and $current[1] -eq ':') {
            $current = $current + '\'
        }
    }
    $parts.Reverse()
    $exact = $root.ToUpperInvariant()
    foreach ($part in $parts) {
        $exact = Join-Path $exact $part
    }
    return $exact
}

function Write-Utf8NoBom {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path,
        [Parameter(Mandatory = $true)]
        [string]$Text
    )

    $encoding = [System.Text.UTF8Encoding]::new($false)
    [System.IO.File]::WriteAllText($Path, $Text, $encoding)
}

# 1. Verify clean checkout at the exact expected commit SHA.
$headSha = (& git -C $RepoRoot rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0) { throw "git rev-parse HEAD failed" }
Assert-Equal -Label "HEAD equals ExpectedSha" -Actual $headSha -Expected $ExpectedSha

$treeSha = (& git -C $RepoRoot rev-parse "HEAD^{tree}").Trim()
if ($LASTEXITCODE -ne 0) { throw "git rev-parse HEAD^{tree} failed" }

$statusLines = @(& git -C $RepoRoot status --porcelain --untracked-files=all)
if ($LASTEXITCODE -ne 0) { throw "git status failed" }
if ($statusLines.Count -gt 0) {
    throw "Working tree is not clean before build."
}

& git -C $RepoRoot diff --exit-code HEAD | Out-Null
if ($LASTEXITCODE -ne 0) {
    throw "Working tree differs from HEAD."
}

# 2. Verify every pinned source and package asset matches reviewed blob + SHA-256.
foreach ($pin in $PinnedFiles) {
    $spec = "HEAD:$($pin.Path)"
    $actualBlob = (& git -C $RepoRoot rev-parse $spec).Trim()
    if ($LASTEXITCODE -ne 0) { throw "Missing pinned path: $($pin.Path)" }
    Assert-Equal -Label "blob $($pin.Path)" -Actual $actualBlob -Expected $pin.Blob

    $actualSha256 = Get-GitBlobSha256 -Repo $RepoRoot -ObjectSpec $spec
    Assert-Equal -Label "sha256 $($pin.Path)" -Actual $actualSha256 -Expected $pin.Sha256
}

# 3. Verify Cargo.lock pins the exact expected Windows FFI crates.
$lockText = Get-Content -LiteralPath (Join-Path $RepoRoot "src-tauri/Cargo.lock") -Raw
$lockBlocks = $lockText -split '(?m)^\[\[package\]\]\r?\n'
foreach ($entry in $PinnedLockEntries) {
    $matched = $false
    foreach ($block in $lockBlocks) {
        if ($block -match "(?m)^name = `"$([regex]::Escape($entry.Name))`"\r?$" -and
            $block -match "(?m)^version = `"$([regex]::Escape($entry.Version))`"\r?$" -and
            $block -match "(?m)^checksum = `"$([regex]::Escape($entry.Checksum))`"\r?$") {
            $matched = $true
            break
        }
    }
    if (-not $matched) {
        throw "Cargo.lock missing pinned $($entry.Name) $($entry.Version) ($($entry.Checksum))"
    }
}
Write-Host "Verified clean checkout, 8 pinned source/asset files, and 3 locked Windows crate checksums."

# 4. Verify host target and build minimal standalone static-CRT release executable.
$rustcInfo = (& rustc -vV) -join $LF
if ($LASTEXITCODE -ne 0) { throw "rustc -vV failed" }
if ($rustcInfo -notmatch '(?m)^host:\s+x86_64-pc-windows-msvc\s*$') {
    throw "Expected rustc host x86_64-pc-windows-msvc, got: $rustcInfo"
}

$prevRustFlags = $env:RUSTFLAGS
$env:RUSTFLAGS = "-C target-feature=+crt-static"
try {
    Push-Location (Join-Path $RepoRoot "src-tauri")
    try {
        & cargo build --locked --release -p mo2-readonly-package
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --locked --release -p mo2-readonly-package failed ($LASTEXITCODE)"
        }
    }
    finally {
        Pop-Location
    }
}
finally {
    if ($null -eq $prevRustFlags) {
        Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
    } else {
        $env:RUSTFLAGS = $prevRustFlags
    }
}

$builtExe = Join-Path $RepoRoot "src-tauri/target/release/mo2_readonly.exe"
if (-not (Test-Path -LiteralPath $builtExe -PathType Leaf)) {
    throw "Expected built executable not found: $builtExe"
}

# 5. Verify static CRT and absence of GUI or GMM DLL imports using dumpbin.
$vsWhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio/Installer/vswhere.exe"
$vsRoot = & $vsWhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$dumpBin = Get-ChildItem -Path "$vsRoot/VC/Tools/MSVC/*/bin/Hostx64/x64/dumpbin.exe" |
    Sort-Object FullName -Descending | Select-Object -First 1
if ($null -eq $dumpBin) {
    throw "Could not locate dumpbin.exe to verify standalone imports"
}

$importsOutput = @(& $dumpBin.FullName /imports $builtExe)
if ($LASTEXITCODE -ne 0) {
    throw "dumpbin /imports failed ($LASTEXITCODE)"
}
$importedDlls = @(
    $importsOutput |
        Where-Object { $_ -match '^\s+[A-Za-z0-9._-]+\.dll\s*$' } |
        ForEach-Object { $_.Trim().ToLowerInvariant() } |
        Sort-Object -Unique
)
Write-Host "mo2_readonly.exe imported DLLs: $($importedDlls -join ', ')"
if ($importedDlls.Count -eq 0) {
    throw "dumpbin reported zero DLL imports; unexpected output format"
}
$forbiddenDlls = @(
    $importedDlls | Where-Object {
        $_ -match '^(vcruntime|msvcp|ucrtbase|api-ms-win-crt-|user32|gdi32|comctl32|dwmapi|ole32|3dmloader|gmm_lib)'
    }
)
if ($forbiddenDlls.Count -gt 0) {
    throw "Standalone executable imports forbidden dynamic CRT/GUI/GMM DLLs: $($forbiddenDlls -join ', ')"
}

# 6. Stage ONLY the exact package contents.
if (Test-Path -LiteralPath $StageDir) {
    Remove-Item -LiteralPath $StageDir -Recurse -Force
}
$null = New-Item -Path $StageDir -ItemType Directory

$stagedExe = Join-Path $StageDir "mo2_readonly.exe"
$stagedCmd = Join-Path $StageDir "run-mo2-readonly.cmd"
$stagedPs1 = Join-Path $StageDir "run-mo2-readonly.ps1"
$stagedReadme = Join-Path $StageDir "README.txt"
$stagedLicense = Join-Path $StageDir "LICENSE"
$stagedRev = Join-Path $StageDir "SOURCE_REVISION.txt"

Copy-Item -LiteralPath $builtExe -Destination $stagedExe
Copy-Item -LiteralPath (Join-Path $PSScriptRoot "run-mo2-readonly.cmd") -Destination $stagedCmd
Copy-Item -LiteralPath (Join-Path $PSScriptRoot "run-mo2-readonly.ps1") -Destination $stagedPs1
Copy-Item -LiteralPath (Join-Path $PSScriptRoot "README.txt") -Destination $stagedReadme
Copy-Item -LiteralPath (Join-Path $RepoRoot "LICENSE") -Destination $stagedLicense

# Ensure .cmd is UTF-8 without BOM so cmd.exe never trips on a BOM prefix.
$cmdRaw = Get-Content -LiteralPath $stagedCmd -Raw
$cmdNormalized = ($cmdRaw -replace "\r\n", $LF) -replace $LF, $CRLF
Write-Utf8NoBom -Path $stagedCmd -Text $cmdNormalized

$exeHashBeforeTests = (Get-FileHash -LiteralPath $stagedExe -Algorithm SHA256).Hash.ToLowerInvariant()

$packagedHashes = @(
    @("mo2_readonly.exe", $stagedExe)
    @("run-mo2-readonly.cmd", $stagedCmd)
    @("run-mo2-readonly.ps1", $stagedPs1)
    @("README.txt", $stagedReadme)
    @("LICENSE", $stagedLicense)
) | ForEach-Object {
    $fileHash = (Get-FileHash -LiteralPath $_[1] -Algorithm SHA256).Hash.ToLowerInvariant()
    "  $($_[0].PadRight(22)) $fileHash"
}

$pinnedLines = $PinnedFiles | ForEach-Object {
    "  $($_.Path)  blob=$($_.Blob)  sha256=$($_.Sha256)"
}

$revLines = @(
    "Repository: Derek-X-Wang/gmm"
    "License: GPL-3.0-or-later (see LICENSE)"
    "Workflow: .github/workflows/mo2-readonly-package.yml"
    "Workflow-Run: $(if ([string]::IsNullOrEmpty($RunUrl)) { 'local' } else { $RunUrl })"
    "Commit-SHA: $headSha"
    "Tree-SHA: $treeSha"
    "Target: x86_64-pc-windows-msvc (+crt-static, release)"
    ""
    "Pinned-Source-Files (canonical git blob SHA-1 and SHA-256):"
) + $pinnedLines + @(
    ""
    "Packaged-Files (SHA-256 of bytes in this archive):"
) + $packagedHashes + @(
    ""
)
Write-Utf8NoBom -Path $stagedRev -Text ($revLines -join $CRLF)

# 7. Run synthetic tests on the exact staged executable and staged launcher.
$tempBase = if ([string]::IsNullOrEmpty($env:RUNNER_TEMP)) {
    [System.IO.Path]::GetTempPath()
} else {
    $env:RUNNER_TEMP
}
$verifyRootRaw = Join-Path $tempBase ("mo2-readonly-verify-" + [guid]::NewGuid().ToString("N"))
$null = New-Item -Path $verifyRootRaw -ItemType Directory
try {
    $verifyRoot = Get-ExactDiskPath -Path $verifyRootRaw
    if ($verifyRoot.Contains('~')) {
        throw "Verification temp path unexpectedly contains '~': $verifyRoot"
    }

    $portable = Join-Path $verifyRoot "Portable"
    $sampleProfileDir = Join-Path $portable "profiles\Sample Profile"
    $null = New-Item -Path $sampleProfileDir -ItemType Directory

    Write-Utf8NoBom -Path (Join-Path $portable "ModOrganizer.ini") -Text (
        "[General]" + $LF + "gameName=Skyrim Special Edition" + $LF
    )
    Write-Utf8NoBom -Path (Join-Path $sampleProfileDir "modlist.txt") -Text (
        "# generated" + $CRLF +
        "+High Mod" + $CRLF +
        "-Low Mod" + $CRLF +
        "-Group_separator" + $CRLF +
        "*DLC: Dawnguard" + $CRLF +
        "*Unmanaged: LoosePlugin" + $CRLF
    )
    Write-Utf8NoBom -Path (Join-Path $sampleProfileDir "plugins.txt") -Text (
        "*Patch.esp" + $CRLF + "Off.esp" + $CRLF
    )
    Write-Utf8NoBom -Path (Join-Path $sampleProfileDir "loadorder.txt") -Text (
        "Skyrim.esm" + $CRLF + "Patch.esp" + $CRLF + "Off.esp" + $CRLF
    )

    $expectedHealthy = @(
        "EXPERIMENTAL read-only view of saved MO2 profile lists. Nothing was changed."
        "Game: Skyrim Special Edition"
        "Profile: Sample Profile"
        ""
        "Mods managed by MO2 (highest file priority first; separators not listed)"
        "  1. [enabled]  High Mod"
        "  2. [disabled] Low Mod"
        ""
        "Entries MO2 does not manage (labels from modlist.txt)"
        "  1. DLC: Dawnguard"
        "  2. Unmanaged: LoosePlugin"
        ""
        "Plugin on/off (plugins.txt; load order is the next list)"
        "  1. [enabled]  Patch.esp"
        "  2. [disabled] Off.esp"
        ""
        "Plugin load order (loadorder.txt, first loaded first)"
        "  1. Skyrim.esm"
        "  2. Patch.esp"
        "  3. Off.esp"
        ""
        "Not checked or worth knowing"
        "  - The files the game actually sees were not checked."
        "  - Plugins the game loads without listing them were not checked."
        "  - Which archives the game loads is unknown."
        "  - The game's effective INI settings are unknown."
        "  - Some entries are not managed by MO2."
        "  - plugins.txt and loadorder.txt name different plugins. This can be normal."
        ""
    ) -join $LF

    # 7a. Direct staged EXE: healthy profile + unchanged bytes.
    $before = Get-TreeSnapshot -Root $portable
    $res = Invoke-IsolatedProcess -FileName $stagedExe -ArgList @("--instance", $portable, "--profile", "Sample Profile") -WorkingDirectory $StageDir
    Assert-Equal -Label "direct healthy exit" -Actual $res.ExitCode -Expected 0
    Assert-Equal -Label "direct healthy stderr" -Actual $res.Stderr -Expected ""
    Assert-Equal -Label "direct healthy stdout" -Actual $res.Stdout -Expected $expectedHealthy
    Assert-Equal -Label "direct healthy unchanged bytes" -Actual (Get-TreeSnapshot -Root $portable) -Expected $before

    # 7b. Staged CMD launcher (interactive stdin): healthy profile + unchanged bytes.
    $cmdExe = Join-Path ([Environment]::SystemDirectory) "cmd.exe"
    $psExe = Join-Path ([Environment]::SystemDirectory) "WindowsPowerShell\v1.0\powershell.exe"
    $cmdRawArgs = '/c "' + $stagedCmd + '"'
    $res = Invoke-IsolatedProcess -FileName $cmdExe -RawArguments $cmdRawArgs -WorkingDirectory $StageDir -StdinText ($portable + $CRLF + "Sample Profile" + $CRLF)
    Assert-Equal -Label "cmd launcher healthy exit" -Actual $res.ExitCode -Expected 0
    Assert-Equal -Label "cmd launcher healthy stderr" -Actual $res.Stderr -Expected ""
    Assert-Equal -Label "cmd launcher healthy stdout" -Actual $res.Stdout -Expected $expectedHealthy
    Assert-Equal -Label "cmd launcher healthy unchanged bytes" -Actual (Get-TreeSnapshot -Root $portable) -Expected $before

    # 7c. Staged PS1 launcher (explicit flags): healthy profile + unchanged bytes.
    $res = Invoke-IsolatedProcess -FileName $psExe -ArgList @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", $stagedPs1, "-InstancePath", $portable, "-ProfileName", "Sample Profile", "-NoPause") -WorkingDirectory $StageDir
    Assert-Equal -Label "ps1 launcher healthy exit" -Actual $res.ExitCode -Expected 0
    Assert-Equal -Label "ps1 launcher healthy stderr" -Actual $res.Stderr -Expected ""
    Assert-Equal -Label "ps1 launcher healthy stdout" -Actual $res.Stdout -Expected $expectedHealthy
    Assert-Equal -Label "ps1 launcher healthy unchanged bytes" -Actual (Get-TreeSnapshot -Root $portable) -Expected $before

    # 7d. Direct staged EXE: missing and incomplete arguments.
    foreach ($badArgs in @(
        @()
        @("--instance", "PrivatePath")
        @("--profile", "PrivateName", "--instance", "PrivatePath")
        @("PrivatePath", "PrivateName")
    )) {
        $res = Invoke-IsolatedProcess -FileName $stagedExe -ArgList $badArgs -WorkingDirectory $StageDir
        Assert-Equal -Label "usage exit" -Actual $res.ExitCode -Expected 2
        Assert-Equal -Label "usage stdout" -Actual $res.Stdout -Expected ""
        if (-not $res.Stderr.Contains("usage: mo2_readonly")) {
            throw "Expected usage message, got: $($res.Stderr)"
        }
        if ($res.Stderr.Contains("Private")) {
            throw "Usage output echoed private input: $($res.Stderr)"
        }
    }

    # 7e. Launcher missing/partial arguments must refuse without reading or echoing.
    $res = Invoke-IsolatedProcess -FileName $cmdExe -RawArguments $cmdRawArgs -WorkingDirectory $StageDir -StdinText ($portable + $CRLF + $CRLF)
    Assert-Equal -Label "cmd blank profile exit" -Actual $res.ExitCode -Expected 2
    Assert-Equal -Label "cmd blank profile stdout" -Actual $res.Stdout -Expected ""
    if ($res.Stderr.Contains("Portable")) {
        throw "Launcher blank-profile stderr echoed input: $($res.Stderr)"
    }
    $res = Invoke-IsolatedProcess -FileName $psExe -ArgList @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", $stagedPs1, "-InstancePath", $portable, "-NoPause") -WorkingDirectory $StageDir
    Assert-Equal -Label "ps1 partial args exit" -Actual $res.ExitCode -Expected 2
    Assert-Equal -Label "ps1 partial args stdout" -Actual $res.Stdout -Expected ""
    if ($res.Stderr.Contains("Portable")) {
        throw "Launcher partial-args stderr echoed input: $($res.Stderr)"
    }

    # 7f. Launcher literal argument handling: valid Windows path/profile containing
    # batch and PowerShell metacharacters must pass verbatim with unchanged bytes.
    $trickyName = 'MO2 & (Test) %TEMP% !PATH! ; $env:USERNAME'
    $trickyRoot = Join-Path $verifyRoot $trickyName
    $trickyProfileDir = Join-Path $trickyRoot ("profiles\" + $trickyName)
    $null = New-Item -Path $trickyProfileDir -ItemType Directory
    Write-Utf8NoBom -Path (Join-Path $trickyRoot "ModOrganizer.ini") -Text (
        "[General]" + $LF + "gameName=Fallout 4" + $LF
    )
    Write-Utf8NoBom -Path (Join-Path $trickyProfileDir "modlist.txt") -Text ("+One Mod" + $CRLF)
    Write-Utf8NoBom -Path (Join-Path $trickyProfileDir "plugins.txt") -Text ("*One.esp" + $CRLF)
    Write-Utf8NoBom -Path (Join-Path $trickyProfileDir "loadorder.txt") -Text ("One.esp" + $CRLF)

    $trickyBefore = Get-TreeSnapshot -Root $trickyRoot
    $res = Invoke-IsolatedProcess -FileName $cmdExe -RawArguments $cmdRawArgs -WorkingDirectory $StageDir -StdinText ($trickyRoot + $CRLF + $trickyName + $CRLF)
    Assert-Equal -Label "cmd tricky literal exit" -Actual $res.ExitCode -Expected 0
    Assert-Equal -Label "cmd tricky literal stderr" -Actual $res.Stderr -Expected ""
    if (-not $res.Stdout.Contains("Profile: $trickyName" + $LF)) {
        throw "CMD launcher altered literal metacharacter profile: $($res.Stdout)"
    }
    Assert-Equal -Label "cmd tricky literal unchanged bytes" -Actual (Get-TreeSnapshot -Root $trickyRoot) -Expected $trickyBefore

    $res = Invoke-IsolatedProcess -FileName $psExe -ArgList @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", $stagedPs1, "-InstancePath", $trickyRoot, "-ProfileName", $trickyName, "-NoPause") -WorkingDirectory $StageDir
    Assert-Equal -Label "ps1 tricky literal exit" -Actual $res.ExitCode -Expected 0
    Assert-Equal -Label "ps1 tricky literal stderr" -Actual $res.Stderr -Expected ""
    if (-not $res.Stdout.Contains("Profile: $trickyName" + $LF)) {
        throw "PS1 launcher altered literal metacharacter profile: $($res.Stdout)"
    }
    Assert-Equal -Label "ps1 tricky literal unchanged bytes" -Actual (Get-TreeSnapshot -Root $trickyRoot) -Expected $trickyBefore

    # 7g. Launcher injection and quote/backslash payloads must never execute and
    # must produce path-free refusal with unchanged bytes.
    $sentinel = Join-Path $verifyRoot "pwned.sentinel"
    $injectionPayloads = @(
        @($portable + '\', 'Sample Profile')
        @($portable, '" & echo PWNED > "' + $sentinel + '" & "')
        @($portable, '$(New-Item -Path "' + $sentinel + '" -ItemType File)')
        @('"' + $portable + '" & echo PWNED > "' + $sentinel + '"', 'Sample Profile')
    )
    foreach ($pair in $injectionPayloads) {
        $res = Invoke-IsolatedProcess -FileName $cmdExe -RawArguments $cmdRawArgs -WorkingDirectory $StageDir -StdinText ($pair[0] + $CRLF + $pair[1] + $CRLF)
        Assert-Equal -Label "injection cmd exit" -Actual $res.ExitCode -Expected 1
        Assert-Equal -Label "injection cmd stdout" -Actual $res.Stdout -Expected ""
        if (-not $res.Stderr.StartsWith("REFUSED, no result shown: ")) {
            throw "Injection payload did not yield fixed refusal: $($res.Stderr)"
        }
        foreach ($secret in @("Portable", "Sample Profile", "PWNED", "pwned.sentinel", $verifyRoot)) {
            if ($res.Stderr.Contains($secret)) {
                throw "Injection refusal echoed '$secret': $($res.Stderr)"
            }
        }
        if (Test-Path -LiteralPath $sentinel) {
            throw "Command injection executed via launcher!"
        }
        Assert-Equal -Label "injection unchanged bytes" -Actual (Get-TreeSnapshot -Root $portable) -Expected $before
    }

    # 7h. Missing and mismatched lists on staged EXE + unchanged bytes.
    Remove-Item -LiteralPath (Join-Path $sampleProfileDir "loadorder.txt")
    $beforeMissing = Get-TreeSnapshot -Root $portable
    $res = Invoke-IsolatedProcess -FileName $stagedExe -ArgList @("--instance", $portable, "--profile", "Sample Profile") -WorkingDirectory $StageDir
    Assert-Equal -Label "missing loadorder exit" -Actual $res.ExitCode -Expected 0
    if (-not $res.Stdout.Contains("NOT READ: loadorder.txt is missing")) {
        throw "Missing loadorder was not reported: $($res.Stdout)"
    }
    Assert-Equal -Label "missing loadorder unchanged bytes" -Actual (Get-TreeSnapshot -Root $portable) -Expected $beforeMissing

    Write-Utf8NoBom -Path (Join-Path $sampleProfileDir "loadorder.txt") -Text ("Off.esp" + $LF + "Patch.esp" + $LF)
    $beforeMismatch = Get-TreeSnapshot -Root $portable
    $res = Invoke-IsolatedProcess -FileName $stagedExe -ArgList @("--instance", $portable, "--profile", "Sample Profile") -WorkingDirectory $StageDir
    Assert-Equal -Label "mismatched order exit" -Actual $res.ExitCode -Expected 0
    if (-not $res.Stdout.Contains("order shared plugins differently. Neither was corrected.")) {
        throw "Mismatched plugin order warning missing: $($res.Stdout)"
    }
    Assert-Equal -Label "mismatched order unchanged bytes" -Actual (Get-TreeSnapshot -Root $portable) -Expected $beforeMismatch

    # 7i. Refusal categories on staged EXE: path-free stderr + unchanged bytes.
    $refusalCases = @(
        @{ Profile = "Private Missing"; Reason = "that profile was not found" }
        @{ Profile = "../Private"; Reason = "a path or a name is not supported" }
    )
    foreach ($case in $refusalCases) {
        $snap = Get-TreeSnapshot -Root $portable
        $res = Invoke-IsolatedProcess -FileName $stagedExe -ArgList @("--instance", $portable, "--profile", $case.Profile) -WorkingDirectory $StageDir
        Assert-Equal -Label "refusal exit ($($case.Reason))" -Actual $res.ExitCode -Expected 1
        Assert-Equal -Label "refusal stdout ($($case.Reason))" -Actual $res.Stdout -Expected ""
        if (-not $res.Stderr.StartsWith("REFUSED, no result shown: ") -or -not $res.Stderr.Contains($case.Reason)) {
            throw "Unexpected refusal stderr: $($res.Stderr)"
        }
        foreach ($privateToken in @("Portable", "Sample Profile", "Private", "High Mod", "../elsewhere", $verifyRoot)) {
            if ($res.Stderr.Contains($privateToken)) {
                throw "Refusal stderr echoed private token '$privateToken': $($res.Stderr)"
            }
        }
        Assert-Equal -Label "refusal unchanged bytes ($($case.Reason))" -Actual (Get-TreeSnapshot -Root $portable) -Expected $snap
    }

    Write-Utf8NoBom -Path (Join-Path $sampleProfileDir "modlist.txt") -Text ("+High Mod" + $LF + "+Unmanaged: PrivatePlugin" + $LF)
    $snap = Get-TreeSnapshot -Root $portable
    $res = Invoke-IsolatedProcess -FileName $stagedExe -ArgList @("--instance", $portable, "--profile", "Sample Profile") -WorkingDirectory $StageDir
    Assert-Equal -Label "unsafe row refusal exit" -Actual $res.ExitCode -Expected 1
    Assert-Equal -Label "unsafe row refusal stdout" -Actual $res.Stdout -Expected ""
    if (-not $res.Stderr.StartsWith("REFUSED, no result shown: ") -or -not $res.Stderr.Contains("names containing ~")) {
        throw "Unexpected unsafe-row refusal stderr: $($res.Stderr)"
    }
    foreach ($privateToken in @("Portable", "Sample Profile", "Private", "High Mod", $verifyRoot)) {
        if ($res.Stderr.Contains($privateToken)) {
            throw "Unsafe-row refusal echoed '$privateToken': $($res.Stderr)"
        }
    }
    Assert-Equal -Label "unsafe row unchanged bytes" -Actual (Get-TreeSnapshot -Root $portable) -Expected $snap

    Write-Utf8NoBom -Path (Join-Path $portable "ModOrganizer.ini") -Text (
        "[General]" + $LF + "gameName=Skyrim Special Edition" + $LF +
        "[Settings]" + $LF + "profiles_directory=../elsewhere" + $LF
    )
    $snap = Get-TreeSnapshot -Root $portable
    $res = Invoke-IsolatedProcess -FileName $stagedExe -ArgList @("--instance", $portable, "--profile", "Sample Profile") -WorkingDirectory $StageDir
    Assert-Equal -Label "redirect refusal exit" -Actual $res.ExitCode -Expected 1
    Assert-Equal -Label "redirect refusal stdout" -Actual $res.Stdout -Expected ""
    if (-not $res.Stderr.StartsWith("REFUSED, no result shown: ") -or -not $res.Stderr.Contains("elsewhere. That is not supported")) {
        throw "Unexpected redirect refusal stderr: $($res.Stderr)"
    }
    foreach ($privateToken in @("Portable", "Sample Profile", "Private", "High Mod", "../elsewhere", $verifyRoot)) {
        if ($res.Stderr.Contains($privateToken)) {
            throw "Redirect refusal echoed '$privateToken': $($res.Stderr)"
        }
    }
    Assert-Equal -Label "redirect unchanged bytes" -Actual (Get-TreeSnapshot -Root $portable) -Expected $snap
}
finally {
    Remove-Item -LiteralPath $verifyRootRaw -Recurse -Force -ErrorAction SilentlyContinue
}

# 8. Final allowlist and binary-immutability check on the exact staging folder.
$expectedFiles = @(
    "LICENSE"
    "README.txt"
    "SOURCE_REVISION.txt"
    "mo2_readonly.exe"
    "run-mo2-readonly.cmd"
    "run-mo2-readonly.ps1"
)
$actualItems = @(Get-ChildItem -LiteralPath $StageDir -Recurse -Force)
if (@($actualItems | Where-Object { $_.PSIsContainer }).Count -gt 0) {
    throw "Staging directory unexpectedly contains subdirectories."
}
$actualNames = @($actualItems | ForEach-Object { $_.Name } | Sort-Object)
Assert-Equal -Label "staged file allowlist" -Actual ($actualNames -join ",") -Expected ($expectedFiles -join ",")

$exeHashAfterTests = (Get-FileHash -LiteralPath $stagedExe -Algorithm SHA256).Hash.ToLowerInvariant()
Assert-Equal -Label "staged executable unchanged after tests" -Actual $exeHashAfterTests -Expected $exeHashBeforeTests

Write-Host "Staged and verified all 6 package files cleanly. mo2_readonly.exe SHA-256: $exeHashAfterTests"
