# A capability observation only. Never open an app, move focus, send input,
# change a token/account/session, or report a desktop test as passing.
param([switch]$ObservationOnly)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not $ObservationOnly) {
    # The observer inherits the same Windows identity and session, but not the
    # Actions step environment. Its only output accepted here is a fixed verdict.
    $result = 'NOT-RUN reason=observer_unknown'
    $observerProcess = $null
    try {
        $start = [System.Diagnostics.ProcessStartInfo]::new()
        $start.FileName = [Environment]::ProcessPath
        $start.ArgumentList.Add('-NoProfile')
        $start.ArgumentList.Add('-NonInteractive')
        $start.ArgumentList.Add('-File')
        $start.ArgumentList.Add($PSCommandPath)
        $start.ArgumentList.Add('-ObservationOnly')
        $start.UseShellExecute = $false
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $start.WorkingDirectory = [Environment]::SystemDirectory
        $start.Environment.Clear()
        foreach ($name in @('SystemRoot', 'windir', 'SystemDrive', 'TEMP', 'TMP')) {
            $value = [Environment]::GetEnvironmentVariable($name)
            if ($null -ne $value) {
                $start.Environment[$name] = $value
            }
        }
        $start.Environment['PATH'] = [Environment]::SystemDirectory
        $observerProcess = [System.Diagnostics.Process]::Start($start)
        $outputTask = $observerProcess.StandardOutput.ReadToEndAsync()
        $errorTask = $observerProcess.StandardError.ReadToEndAsync()
        if ($observerProcess.WaitForExit(60000)) {
            $candidate = $outputTask.GetAwaiter().GetResult().Trim()
            # Drain and discard diagnostic output (it may include host paths).
            $null = $errorTask.GetAwaiter().GetResult()
            $allowed = '^NOT-RUN reason=(administrator_group_present admin_deny_only=(true|false) elevated=(true|false) elevation_type=[123] desktop=not-run|elevated_linked_or_restricted_token|ordinary_token_unverified|session_not_active_unlocked_console|input_desktop_not_visible_default|foreground_not_visible_same_session|owned_focus_uia_input_unproved token=ordinary_candidate desktop=active_unlocked_visible_default|observation_unknown)$'
            if ($observerProcess.ExitCode -eq 0 -and $candidate -cmatch $allowed) {
                $result = $candidate
            }
        } else {
            $result = 'NOT-RUN reason=observer_timeout'
        }
    } catch {
        $result = 'NOT-RUN reason=observer_unknown'
    } finally {
        if ($null -ne $observerProcess) {
            try {
                if (-not $observerProcess.HasExited) {
                    $observerProcess.Kill($true)
                    $null = $observerProcess.WaitForExit(5000)
                }
            } catch {
                $result = 'NOT-RUN reason=observer_cleanup_unknown'
            } finally {
                $observerProcess.Dispose()
            }
        }
    }
    Write-Output "Native ZIP desktop: $result"
    exit 0
}

try {
    # Read the actual process access token, including disabled/deny-only group
    # SIDs. WindowsPrincipal.IsInRole alone can miss a filtered administrator.
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class ZipDesktopObservation
{
    private const int TokenGroups = 2, TokenType = 8, TokenSessionId = 12;
    private const int TokenElevationType = 18, TokenElevation = 20;
    private const int TokenHasRestrictions = 21, TokenIntegrityLevel = 25;
    private const int TokenUIAccess = 26, TokenIsAppContainer = 29;

    [StructLayout(LayoutKind.Sequential)]
    private struct SidAndAttributes { public IntPtr Sid; public uint Attributes; }
    [StructLayout(LayoutKind.Sequential)]
    private struct TokenGroupsHeader { public uint GroupCount; public SidAndAttributes First; }

    [DllImport("kernel32.dll")] private static extern IntPtr GetCurrentProcess();
    [DllImport("kernel32.dll")] private static extern uint GetCurrentProcessId();
    [DllImport("kernel32.dll")] private static extern uint GetCurrentThreadId();
    [DllImport("kernel32.dll")] private static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll")] private static extern bool ProcessIdToSessionId(uint pid, out uint session);
    [DllImport("kernel32.dll")] private static extern uint WTSGetActiveConsoleSessionId();
    [DllImport("advapi32.dll")] private static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
    [DllImport("advapi32.dll")] private static extern bool GetTokenInformation(IntPtr token, int kind, IntPtr buffer, int size, out int required);
    [DllImport("advapi32.dll")] private static extern bool IsWellKnownSid(IntPtr sid, int kind);
    [DllImport("advapi32.dll")] private static extern IntPtr GetSidSubAuthorityCount(IntPtr sid);
    [DllImport("advapi32.dll")] private static extern IntPtr GetSidSubAuthority(IntPtr sid, uint index);
    [DllImport("wtsapi32.dll", ExactSpelling = true)] private static extern bool WTSQuerySessionInformationW(IntPtr server, uint session, int kind, out IntPtr buffer, out int size);
    [DllImport("wtsapi32.dll")] private static extern void WTSFreeMemory(IntPtr buffer);
    [DllImport("user32.dll")] private static extern IntPtr GetProcessWindowStation();
    [DllImport("user32.dll")] private static extern IntPtr GetThreadDesktop(uint thread);
    [DllImport("user32.dll")] private static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
    [DllImport("user32.dll")] private static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)] private static extern bool GetUserObjectInformationW(IntPtr handle, int index, StringBuilder name, int size, out int required);
    [DllImport("user32.dll", EntryPoint = "GetUserObjectInformationW", ExactSpelling = true)] private static extern bool GetObjectFlags(IntPtr handle, int index, IntPtr buffer, int size, out int required);
    [DllImport("user32.dll")] private static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);

    private static IntPtr ReadToken(IntPtr token, int kind, out int size)
    {
        GetTokenInformation(token, kind, IntPtr.Zero, 0, out size);
        if (size <= 0 || size > 1048576) throw new InvalidOperationException();
        IntPtr buffer = Marshal.AllocHGlobal(size);
        if (!GetTokenInformation(token, kind, buffer, size, out int written) || written != size) {
            Marshal.FreeHGlobal(buffer);
            throw new InvalidOperationException();
        }
        return buffer;
    }

    private static int TokenNumber(IntPtr token, int kind)
    {
        IntPtr buffer = ReadToken(token, kind, out int size);
        try {
            if (size != 4) throw new InvalidOperationException();
            return Marshal.ReadInt32(buffer);
        } finally { Marshal.FreeHGlobal(buffer); }
    }

    private static int AdminGroup(IntPtr token)
    {
        IntPtr buffer = ReadToken(token, TokenGroups, out int size);
        try {
            int offset = (int)Marshal.OffsetOf(typeof(TokenGroupsHeader), "First");
            int stride = Marshal.SizeOf(typeof(SidAndAttributes));
            if (size < offset) throw new InvalidOperationException();
            int count = Marshal.ReadInt32(buffer);
            if (count < 0 || count > (size - offset) / stride) throw new InvalidOperationException();
            for (int i = 0; i < count; i++) {
                SidAndAttributes group = Marshal.PtrToStructure<SidAndAttributes>(IntPtr.Add(buffer, offset + i * stride));
                if (group.Sid == IntPtr.Zero) throw new InvalidOperationException();
                // WinBuiltinAdministratorsSid, including SE_GROUP_USE_FOR_DENY_ONLY.
                if (IsWellKnownSid(group.Sid, 26)) return (group.Attributes & 0x10) != 0 ? 2 : 1;
            }
            return 0;
        } finally { Marshal.FreeHGlobal(buffer); }
    }

    private static bool MediumIntegrity(IntPtr token)
    {
        IntPtr buffer = ReadToken(token, TokenIntegrityLevel, out int size);
        try {
            if (size < Marshal.SizeOf(typeof(SidAndAttributes))) throw new InvalidOperationException();
            IntPtr sid = Marshal.PtrToStructure<SidAndAttributes>(buffer).Sid;
            if (sid == IntPtr.Zero) throw new InvalidOperationException();
            int count = Marshal.ReadByte(GetSidSubAuthorityCount(sid));
            return count > 0 && Marshal.ReadInt32(GetSidSubAuthority(sid, (uint)(count - 1))) == 0x2000;
        } finally { Marshal.FreeHGlobal(buffer); }
    }

    private static bool ActiveUnlockedConsole(uint session)
    {
        if (session == 0 || session != WTSGetActiveConsoleSessionId()) return false;
        // x64 WTSINFOEXW contains a DWORD Level then an 8-aligned union
        // (the level-1 structure contains LARGE_INTEGERs). Read only the
        // documented session-ID/state/flags prefix, never account names.
        if (IntPtr.Size != 8 || !WTSQuerySessionInformationW(IntPtr.Zero, session, 25, out IntPtr data, out int size)) return false;
        try {
            return size >= 20 && Marshal.ReadInt32(data, 0) == 1 &&
                (uint)Marshal.ReadInt32(data, 8) == session &&
                Marshal.ReadInt32(data, 12) == 0 && Marshal.ReadInt32(data, 16) == 1;
        } finally { WTSFreeMemory(data); }
    }

    private static bool Named(IntPtr handle, string expected)
    {
        StringBuilder name = new StringBuilder(256);
        return handle != IntPtr.Zero && GetUserObjectInformationW(handle, 2, name, name.Capacity * 2, out int unused) &&
            String.Equals(name.ToString(), expected, StringComparison.OrdinalIgnoreCase);
    }

    private static bool VisibleStation(IntPtr station)
    {
        IntPtr flags = Marshal.AllocHGlobal(12);
        try {
            // USEROBJECTFLAGS: two BOOLs followed by DWORD dwFlags. WSF_VISIBLE = 1.
            return GetObjectFlags(station, 1, flags, 12, out int size) && size == 12 && (Marshal.ReadInt32(flags, 8) & 1) != 0;
        } finally { Marshal.FreeHGlobal(flags); }
    }

    public static string Observe()
    {
        const string prefix = "NOT-RUN reason=";
        if (!OpenProcessToken(GetCurrentProcess(), 0x0008, out IntPtr token)) return prefix + "observation_unknown";
        int session;
        try {
            int admin = AdminGroup(token);
            int elevated = TokenNumber(token, TokenElevation);
            int elevationType = TokenNumber(token, TokenElevationType);
            if (elevated < 0 || elevated > 1 || elevationType < 1 || elevationType > 3) return prefix + "observation_unknown";
            if (admin != 0) return prefix + "administrator_group_present admin_deny_only=" + (admin == 2 ? "true" : "false") +
                " elevated=" + (elevated != 0 ? "true" : "false") + " elevation_type=" + elevationType + " desktop=not-run";
            if (elevated != 0 || elevationType != 1 || TokenNumber(token, TokenHasRestrictions) != 0) return prefix + "elevated_linked_or_restricted_token";
            if (TokenNumber(token, TokenType) != 1 || TokenNumber(token, TokenUIAccess) != 0 || TokenNumber(token, TokenIsAppContainer) != 0 || !MediumIntegrity(token)) return prefix + "ordinary_token_unverified";
            session = TokenNumber(token, TokenSessionId);
        } finally { CloseHandle(token); }
        // No input, no owned window creation, and no privileged workaround.
        if (session <= 0 || !ProcessIdToSessionId(GetCurrentProcessId(), out uint processSession) || (uint)session != processSession || !ActiveUnlockedConsole(processSession)) return prefix + "session_not_active_unlocked_console";
        IntPtr station = GetProcessWindowStation();
        if (!Named(station, "WinSta0") || !VisibleStation(station) || !Named(GetThreadDesktop(GetCurrentThreadId()), "Default")) return prefix + "input_desktop_not_visible_default";
        IntPtr input = OpenInputDesktop(0, false, 1); // DESKTOP_READOBJECTS only
        try {
            if (!Named(input, "Default")) return prefix + "input_desktop_not_visible_default";
        } finally { if (input != IntPtr.Zero) CloseDesktop(input); }
        IntPtr foreground = GetForegroundWindow();
        if (foreground == IntPtr.Zero || !IsWindowVisible(foreground) || GetWindowThreadProcessId(foreground, out uint pid) == 0 || !ProcessIdToSessionId(pid, out uint foregroundSession) || foregroundSession != processSession) return prefix + "foreground_not_visible_same_session";
        // No owned test dialog exists in this observation-only pilot, so there
        // is no valid target for UIA, focus or real keyboard input proof.
        return prefix + "owned_focus_uia_input_unproved token=ordinary_candidate desktop=active_unlocked_visible_default";
    }
}
'@
    [Console]::WriteLine([ZipDesktopObservation]::Observe())
} catch {
    # Do not propagate native exception detail or PowerShell paths.
    [Console]::WriteLine('NOT-RUN reason=observation_unknown')
}
