[CmdletBinding(PositionalBinding = $false)]
param(
    [string]$InstancePath,
    [string]$ProfileName,
    [switch]$NoPause
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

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

function Wait-IfInteractive {
    param(
        [int]$ExitCode
    )

    if (-not $NoPause -and -not [Console]::IsInputRedirected) {
        [Console]::WriteLine()
        [Console]::Write("Done (exit code $ExitCode). Press Enter to close...")
        $null = [Console]::ReadLine()
    }
}

$hasInstance = $PSBoundParameters.ContainsKey("InstancePath")
$hasProfile = $PSBoundParameters.ContainsKey("ProfileName")

if ($hasInstance -xor $hasProfile) {
    [Console]::Error.WriteLine("Both -InstancePath and -ProfileName are required. Nothing was read.")
    Wait-IfInteractive -ExitCode 2
    exit 2
}

if (-not $hasInstance -and -not $hasProfile) {
    if (-not [Console]::IsInputRedirected) {
        [Console]::WriteLine("EXPERIMENTAL read-only MO2 profile viewer. Nothing will be changed.")
        [Console]::WriteLine("Close Mod Organizer 2 first. Nothing is discovered or guessed.")
        [Console]::WriteLine("Enter the exact instance folder path (no quotes, no trailing backslash) and profile name.")
        [Console]::WriteLine()
        [Console]::Write("Instance folder: ")
    }
    $InstancePath = [Console]::ReadLine()
    if (-not [Console]::IsInputRedirected) {
        [Console]::Write("Profile name: ")
    }
    $ProfileName = [Console]::ReadLine()
}

if ([string]::IsNullOrEmpty($InstancePath) -or [string]::IsNullOrEmpty($ProfileName)) {
    [Console]::Error.WriteLine("Both an instance folder and a profile name are required. Nothing was read.")
    Wait-IfInteractive -ExitCode 2
    exit 2
}

if ($InstancePath.IndexOf([char]0) -ge 0 -or $ProfileName.IndexOf([char]0) -ge 0) {
    [Console]::Error.WriteLine("REFUSED, no result shown: a path or a name is not supported.")
    Wait-IfInteractive -ExitCode 1
    exit 1
}

$executable = Join-Path $PSScriptRoot "mo2_readonly.exe"
if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
    [Console]::Error.WriteLine("mo2_readonly.exe was not found next to this launcher. Nothing was read.")
    Wait-IfInteractive -ExitCode 2
    exit 2
}

$encodedArgs = @(
    ConvertTo-Win32Arg -Value "--instance"
    ConvertTo-Win32Arg -Value $InstancePath
    ConvertTo-Win32Arg -Value "--profile"
    ConvertTo-Win32Arg -Value $ProfileName
) -join " "

$process = [System.Diagnostics.Process]::new()
$exitCode = 1
try {
    $process.StartInfo.FileName = $executable
    $process.StartInfo.Arguments = $encodedArgs
    $process.StartInfo.UseShellExecute = $false
    $process.StartInfo.RedirectStandardInput = $false
    $process.StartInfo.RedirectStandardOutput = $false
    $process.StartInfo.RedirectStandardError = $false
    $null = $process.Start()
    $process.WaitForExit()
    $exitCode = $process.ExitCode
}
finally {
    $process.Dispose()
}

Wait-IfInteractive -ExitCode $exitCode
exit $exitCode
