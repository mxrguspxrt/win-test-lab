# labsvc.ps1 - win-test-lab privileged worker (guest side), runs as SYSTEM.
#
# PowerShell 4.0 compatible (Server 2012 R2 baseline). No PS5+ features.
# Baked into the 0 state: copied from the control disc to C:\WTL during the 0-state build and
# started at every boot by the scheduled task "WTL-Svc" (registered while still Administrator),
# running as SYSTEM.
#
# It does the things the logged-on domain user cannot: assign fixed drive letters to the mounted
# discs, run "system" steps with full privilege, and run steps as another lab user (with that
# user's password). It talks only to the filesystem, never the serial port (the logged-on
# user's agent owns COM1 and does the reporting), via a request/response queue under C:\WTL\svc:
#
#   request  C:\WTL\svc\<id>.req.json   {"action":"mount","letter":"X","reserved":"XYF"}   (reserved: the run's letters)
#                                       {"action":"run","path":"X:\\a.bat","cwd":"X:\\","timeout":60,"out":"...","err":"...",
#                                        "env":{"WTL_OS":"..."}}   (env: the run's vars, set for the program)
#                                       {"action":"stop","id":"<the id of a run>"}   {"action":"hello"}
#   result   C:\WTL\svc\<id>.res.json   {"ok":true,...} | {"ok":true,"exit":N,"secs":S} | {"ok":false,"error":".."}
#
# The programs of `run` requests run side by side: such a request is deleted as its program
# starts and answered when it ended, the others answered at once. It loops forever.
#
# This file is as old as the lab it is baked into, so a newer lab.ps1 asks it to start the
# labsvc.ps1 of its own control disc beside it, on a queue of its own (Use-LabWorker there):
#   labsvc.ps1 -Queue C:\WTL\svc2 -Detach   starts itself again as a program of its own, and ends
param([string]$Queue = 'C:\WTL\svc', [switch]$Detach)

$ErrorActionPreference = 'Stop'
$SvcDir = $Queue
$LogFile = 'C:\WTL\labsvc.log'

if ($Detach) {
    # through the shell: it inherits none of the files this one's input and output are
    $again = '-NoProfile -ExecutionPolicy Bypass -File "' + $MyInvocation.MyCommand.Path + '" -Queue "' + $Queue + '"'
    Start-Process -FilePath (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe') -WindowStyle Hidden -ArgumentList $again
    exit 0
}

function Write-SvcLog([string]$Text) {
    try { [System.IO.File]::AppendAllText($LogFile, ((Get-Date).ToString('yyyy-MM-dd HH:mm:ss') + " $Text`r`n")) } catch { }
}

# The last drive letter no volume or network drive uses (Z: down to D:), and none of
# $Reserved (letters like 'XYF': the ones this run's mounts get); $null if none.
function Get-FreeLetter([string]$Reserved = '') {
    $used = @{}
    foreach ($r in [char[]]($Reserved.ToUpper())) { $used["${r}:"] = $true }
    foreach ($v in @(Get-WmiObject -Class Win32_Volume -ErrorAction SilentlyContinue)) { if ($v.DriveLetter) { $used[[string]$v.DriveLetter] = $true } }
    foreach ($d in @(Get-WmiObject -Class Win32_LogicalDisk -ErrorAction SilentlyContinue)) { if ($d.DeviceID) { $used[[string]$d.DeviceID] = $true } }
    foreach ($c in [char[]]'ZYXWVUTSRQPONMLKJIHGFED') {
        if (-not $used.ContainsKey("${c}:")) { return "${c}:" }
    }
    return $null
}

# The disc labelled WTL<LETTER> gets LETTER:. A volume that has that letter already moves:
# a wtl disc (label WTL...: the control disc WTL_LAB, the exec drive WTLEXEC, another mount)
# to a free letter that is none of $Reserved, so it stays reachable; anything else gives the
# letter up.
function Set-MountLetter([string]$Letter, [string]$Reserved = '') {
    $label = 'WTL' + $Letter.ToUpper()
    $target = $Letter.ToUpper() + ':'
    $vol = Get-WmiObject -Class Win32_Volume -Filter "Label='$label'" -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $vol) { throw "no disc labelled $label" }
    if ($vol.DriveLetter -ne $target) {
        $clash = Get-WmiObject -Class Win32_Volume -Filter "DriveLetter='$target'" -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($clash) {
            if ([string]$clash.Label -match '^WTL') {
                # a wtl disc (an earlier mount, the exec drive, the control disc) must keep a
                # letter, or the lab script cannot find it any more
                $free = Get-FreeLetter ($Reserved + $Letter)
                if (-not $free) { throw "no free drive letter to move $($clash.Label) off ${target}" }
                $clash.DriveLetter = $free
            } else { $clash.DriveLetter = $null }
            [void]$clash.Put()
        }
        $vol.DriveLetter = $target
        [void]$vol.Put()
    }
    return $target
}

# Build the (file, argLine) a script path turns into: .ps1 via powershell, .bat/.cmd via cmd,
# .msi via msiexec, anything else run directly. $UserArgs are the step's own arguments.
function Resolve-SvcLaunch([string]$Path, [string]$UserArgs) {
    $ext = [System.IO.Path]::GetExtension($Path).ToLowerInvariant()
    $file = $Path; $argLine = ''
    if ($ext -eq '.ps1') {
        $file = 'powershell.exe'; $argLine = '-NoProfile -ExecutionPolicy Bypass -File "' + $Path + '"'
        if ($UserArgs) { $argLine += ' ' + $UserArgs }
    } elseif ($ext -eq '.bat' -or $ext -eq '.cmd') {
        $file = $env:ComSpec; $argLine = '/d /c ""' + $Path + '"'
        if ($UserArgs) { $argLine += ' ' + $UserArgs }
        $argLine += '"'
    } elseif ($ext -eq '.msi') {
        $file = 'msiexec.exe'; $argLine = '/i "' + $Path + '" /qn /norestart'
        if ($UserArgs) { $argLine += ' ' + $UserArgs }
    } elseif ($UserArgs) {
        $argLine = $UserArgs
    }
    return @($file, $argLine)
}

# The request's env (the run's vars) as a hashtable: WTL_NAME -> value.
function Get-SvcReqEnv($Req) {
    $h = @{}
    if ($Req.env -ne $null) {
        foreach ($p in $Req.env.PSObject.Properties) { $h[[string]$p.Name] = [string]$p.Value }
    }
    return $h
}

# Set $Vars (name -> value) in this process, for the program about to start (Start-Process
# copies the environment); returns the old values for Restore-SvcEnv.
function Set-SvcEnv($Vars) {
    $old = @{}
    foreach ($k in $Vars.Keys) {
        $old[$k] = [Environment]::GetEnvironmentVariable($k, 'Process')
        [Environment]::SetEnvironmentVariable($k, $Vars[$k], 'Process')
    }
    return $old
}

function Restore-SvcEnv($Old) {
    foreach ($k in $Old.Keys) { [Environment]::SetEnvironmentVariable($k, $Old[$k], 'Process') }
}

# The programs that run, one hashtable each: req (the request's file), t0, deadline, keep, stop,
# stdin (its input's file), and proc (a .NET process) or h (what WtlRunAs.Start returned).
$script:Going = @()

# Start the program of a `run` request; its entry for $script:Going.
function Start-SvcRun($Req) {
    $path = [string]$Req.path
    $cwd = [string]$Req.cwd
    $timeout = 60; if ($Req.timeout) { try { $timeout = [int]$Req.timeout } catch { } }
    $outFile = [string]$Req.out
    $errFile = [string]$Req.err
    $userArgs = [string]$Req.args
    $runUser = [string]$Req.user          # run as this account instead of SYSTEM (optional)
    $runPass = [string]$Req.password
    $runDomain = [string]$Req.domain
    $keepRunning = $false; if ($Req.keep_running) { $keepRunning = [bool]$Req.keep_running }
    $stepEnv = Get-SvcReqEnv $Req
    foreach ($f in @($outFile, $errFile)) { if ($f -and (Test-Path -LiteralPath $f)) { Remove-Item -LiteralPath $f -Force } }
    # its input: empty, and its own, since a program left running holds the file
    $inFile = Join-Path $SvcDir ([Guid]::NewGuid().ToString('N') + '.in')
    [System.IO.File]::WriteAllText($inFile, '')

    $resolved = Resolve-SvcLaunch $path $userArgs
    $file = $resolved[0]; $argLine = $resolved[1]
    $t0 = [DateTime]::Now
    $e = @{ req = ''; t0 = $t0; deadline = $t0.AddSeconds([Math]::Max(5, $timeout)); keep = $keepRunning; stop = $false; stdin = $inFile; proc = $null; h = $null }
    try {
        if ($runUser) {
            # as another user (not logged on): SYSTEM logs that account on and starts the program
            # with its token; output still captured. No desktop.
            $e.h = Start-SvcRunAs $file $argLine $cwd $outFile $errFile $inFile $runUser $runPass $runDomain $stepEnv
        } else {
            $sp = @{ FilePath = $file; PassThru = $true; NoNewWindow = $true;
                     RedirectStandardOutput = $outFile; RedirectStandardError = $errFile; RedirectStandardInput = $inFile }
            if ($cwd -and (Test-Path -LiteralPath $cwd)) { $sp['WorkingDirectory'] = $cwd }
            if ($argLine) { $sp['ArgumentList'] = $argLine }
            $oldEnv = Set-SvcEnv $stepEnv
            try { $e.proc = Start-Process @sp } finally { Restore-SvcEnv $oldEnv }
            try { $null = $e.proc.Handle } catch { }
        }
    } catch {
        Remove-Item -LiteralPath $inFile -Force -ErrorAction SilentlyContinue
        throw
    }
    return $e
}

# Has the program of $E ended?
function Test-SvcRunEnded($E) {
    if ($E.proc -ne $null) { return [bool]$E.proc.HasExited }
    return [WtlRunAs]::Ended($E.h)
}

# The answer to the request of $E once its program has ended, $null before. One past its time, or
# asked to stop, is stopped with all it started; one past its time that may go on is left running.
function Get-SvcRunEnd($E) {
    $over = Test-SvcRunEnded $E
    $late = [DateTime]::Now -ge $E.deadline
    if (-not $over -and -not $E.stop -and -not $late) { return $null }
    $res = @{ ok = $true; secs = [Math]::Round(([DateTime]::Now - $E.t0).TotalSeconds, 1) }
    if ($over) {
        $code = -1
        if ($E.proc -ne $null) { try { $E.proc.WaitForExit(); $code = $E.proc.ExitCode } catch { } } else { $code = [WtlRunAs]::ExitCode($E.h) }
        $res['exit'] = $code
    } elseif ($late -and $E.keep -and -not $E.stop) {
        $res['running'] = $true
    } else {
        $id = 0; if ($E.proc -ne $null) { $id = $E.proc.Id } else { $id = $E.h[1] }
        try { & taskkill.exe /T /F /PID $id 2>&1 | Out-Null } catch { }
        try { if ($E.proc -ne $null -and -not $E.proc.HasExited) { $E.proc.Kill() } } catch { }
        if ($E.stop) { $res['stopped'] = $true } else { $res['timed_out'] = $true }
    }
    if ($E.h -ne $null) { [WtlRunAs]::Close($E.h, $over) }
    # one left running holds it; the next worker on this queue clears it away
    Remove-Item -LiteralPath $E.stdin -Force -ErrorAction SilentlyContinue
    return $res
}

# Start a program as another user from SYSTEM: LogonUser + CreateProcessAsUser (what services
# use; CreateProcessWithLogonW, behind Process.Start with credentials, refuses to run from
# LocalSystem). The user's profile is loaded and its environment used; stdin/stdout/stderr are
# files opened here and inherited, so the user needs no rights on C:\WTL. lpDesktop "" puts the
# process on a window station of its own logon session (no desktop; console programs and
# installers are fine).
$SvcRunAsSource = @'
using System;
using System.Runtime.InteropServices;
public static class WtlRunAs {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct STARTUPINFO {
        public int cb; public string lpReserved; public string lpDesktop; public string lpTitle;
        public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public short wShowWindow, cbReserved2; public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }
    [StructLayout(LayoutKind.Sequential)]
    struct SECURITY_ATTRIBUTES { public int nLength; public IntPtr lpSecurityDescriptor; public bool bInheritHandle; }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct PROFILEINFO {
        public int dwSize, dwFlags; public string lpUserName, lpProfilePath, lpDefaultPath, lpServerName, lpPolicyPath;
        public IntPtr hProfile;
    }
    [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool LogonUser(string user, string domain, string password, int type, int provider, out IntPtr token);
    [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CreateProcessAsUser(IntPtr token, string app, string cmd, IntPtr pa, IntPtr ta, bool inherit,
        uint flags, IntPtr env, string cwd, ref STARTUPINFO si, out PROCESS_INFORMATION pi);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern IntPtr CreateFile(string name, uint access, uint share, ref SECURITY_ATTRIBUTES sa, uint disposition, uint flags, IntPtr template);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll")] static extern uint WaitForSingleObject(IntPtr h, uint ms);
    [DllImport("kernel32.dll")] static extern bool GetExitCodeProcess(IntPtr h, out uint code);
    [DllImport("userenv.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool LoadUserProfile(IntPtr token, ref PROFILEINFO pi);
    [DllImport("userenv.dll", SetLastError = true)] static extern bool UnloadUserProfile(IntPtr token, IntPtr profile);
    [DllImport("userenv.dll", SetLastError = true)] static extern bool CreateEnvironmentBlock(out IntPtr env, IntPtr token, bool inherit);
    [DllImport("userenv.dll", SetLastError = true)] static extern bool DestroyEnvironmentBlock(IntPtr env);

    static IntPtr Open(string path, bool write) {
        SECURITY_ATTRIBUTES sa = new SECURITY_ATTRIBUTES();
        sa.nLength = Marshal.SizeOf(typeof(SECURITY_ATTRIBUTES));
        sa.bInheritHandle = true;
        IntPtr h = write ? CreateFile(path, 0x40000000, 3, ref sa, 2, 0x80, IntPtr.Zero)   // GENERIC_WRITE, CREATE_ALWAYS
                         : CreateFile(path, 0x80000000, 3, ref sa, 3, 0x80, IntPtr.Zero);  // GENERIC_READ, OPEN_EXISTING
        if (h == new IntPtr(-1)) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error(), "cannot open " + path);
        return h;
    }

    // The user's environment block ENV with EXTRA ("NAME=value") added or replaced, as a new
    // block (sorted, case-insensitive, as Windows keeps it); free it with Marshal.FreeHGlobal.
    static IntPtr MergeEnv(IntPtr env, string[] extra) {
        System.Collections.Generic.SortedDictionary<string, string> d =
            new System.Collections.Generic.SortedDictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        if (env != IntPtr.Zero) {
            long at = env.ToInt64();
            while (true) {
                string s = Marshal.PtrToStringUni(new IntPtr(at));
                if (string.IsNullOrEmpty(s)) break;
                int eq = s.IndexOf('=', 1);   // from 1: "=C:=C:\" entries start with '='
                if (eq > 0) d[s.Substring(0, eq)] = s.Substring(eq + 1);
                at += (s.Length + 1) * 2;
            }
        }
        foreach (string kv in extra) {
            int eq = kv.IndexOf('=');
            if (eq > 0) d[kv.Substring(0, eq)] = kv.Substring(eq + 1);
        }
        System.Text.StringBuilder sb = new System.Text.StringBuilder();
        foreach (System.Collections.Generic.KeyValuePair<string, string> p in d) sb.Append(p.Key).Append('=').Append(p.Value).Append('\0');
        sb.Append('\0');
        return Marshal.StringToHGlobalUni(sb.ToString());
    }

    // Start CMDLINE as DOMAIN\USER (DOMAIN "." = a local account), with EXTRAENV ("NAME=value")
    // added to the user's environment. Returns { process, pid, token, profile } (profile 0: none
    // loaded), which Ended, ExitCode and at last Close take.
    public static long[] Start(string user, string domain, string password, string cmdline, string cwd,
                               string outPath, string errPath, string inPath, string[] extraEnv) {
        IntPtr token;
        // an interactive logon gives the usual user token; batch, then network, where the user
        // may not log on interactively (e.g. a plain domain user on a DC)
        if (!LogonUser(user, domain, password, 2, 0, out token) && !LogonUser(user, domain, password, 4, 0, out token)
            && !LogonUser(user, domain, password, 3, 0, out token))
            throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error(), "logon as " + domain + "\\" + user + " failed");
        PROFILEINFO prof = new PROFILEINFO();
        prof.dwSize = Marshal.SizeOf(typeof(PROFILEINFO));
        prof.dwFlags = 1;   // PI_NOUI
        prof.lpUserName = user;
        bool profLoaded = LoadUserProfile(token, ref prof);
        IntPtr env;
        if (!CreateEnvironmentBlock(out env, token, false)) env = IntPtr.Zero;
        IntPtr merged = IntPtr.Zero;
        if (extraEnv != null && extraEnv.Length > 0) merged = MergeEnv(env, extraEnv);
        IntPtr hIn = Open(inPath, false), hOut = Open(outPath, true), hErr = Open(errPath, true);
        PROCESS_INFORMATION pi;
        try {
            STARTUPINFO si = new STARTUPINFO();
            si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
            si.lpDesktop = "";
            si.dwFlags = 0x100;   // STARTF_USESTDHANDLES
            si.hStdInput = hIn; si.hStdOutput = hOut; si.hStdError = hErr;
            uint flags = 0x00000400 | 0x08000000;   // CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW
            if (!CreateProcessAsUser(token, null, cmdline, IntPtr.Zero, IntPtr.Zero, true, flags, merged != IntPtr.Zero ? merged : env, cwd, ref si, out pi))
                throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error(), "starting " + cmdline + " as " + domain + "\\" + user + " failed");
        } finally {
            CloseHandle(hIn); CloseHandle(hOut); CloseHandle(hErr);
            if (env != IntPtr.Zero) DestroyEnvironmentBlock(env);
            if (merged != IntPtr.Zero) Marshal.FreeHGlobal(merged);
        }
        CloseHandle(pi.hThread);
        return new long[] { pi.hProcess.ToInt64(), pi.dwProcessId, token.ToInt64(), profLoaded ? prof.hProfile.ToInt64() : 0 };
    }

    public static bool Ended(long[] h) { return WaitForSingleObject(new IntPtr(h[0]), 0) == 0; }

    public static int ExitCode(long[] h) {
        uint c;
        GetExitCodeProcess(new IntPtr(h[0]), out c);
        return (int)c;
    }

    // Done with it. The profile of a program that ENDED is unloaded; one still running uses it.
    public static void Close(long[] h, bool ended) {
        CloseHandle(new IntPtr(h[0]));
        if (ended && h[3] != 0) UnloadUserProfile(new IntPtr(h[2]), new IntPtr(h[3]));
        CloseHandle(new IntPtr(h[2]));
    }
}
'@

# Start a program as another lab user (not the logged-on one): a domain user in an AD lab
# ($Domain = the NetBIOS name), a local user in a workgroup lab ($Domain = '.'). Returns what
# WtlRunAs.Start does.
function Start-SvcRunAs([string]$File, [string]$ArgLine, [string]$Cwd, [string]$OutFile, [string]$ErrFile, [string]$InFile,
                        [string]$User, [string]$Pass, [string]$Domain, $StepEnv = @{}) {
    if (-not ('WtlRunAs' -as [type])) { Add-Type -TypeDefinition $SvcRunAsSource }
    if (-not $Domain) { $Domain = '.' }
    $cmdline = '"' + $File + '"'
    if ($File -notmatch '\\') {
        # a bare program name (powershell.exe, msiexec.exe): CreateProcess finds it on the PATH
        $cmdline = $File
    }
    if ($ArgLine) { $cmdline += ' ' + $ArgLine }
    $wd = $null
    if ($Cwd -and (Test-Path -LiteralPath $Cwd)) { $wd = $Cwd }
    [string[]]$extra = @($StepEnv.Keys | ForEach-Object { [string]$_ + '=' + [string]$StepEnv[$_] })
    try { $h = [WtlRunAs]::Start($User, $Domain, $Pass, $cmdline, $wd, $OutFile, $ErrFile, $InFile, $extra) } catch {
        throw "run as ${Domain}\${User} failed: $($_.Exception.Message)"
    }
    return , $h
}

# The domain's secure channel verified, and reset while it is not up, for up to 2 min. A member
# booted together with its DC may have asked for it before the DC answered (Server 2019 then keeps
# ERROR_NO_LOGON_SERVERS until Netlogon retries, minutes later); only an administrator may reset it.
# (nltest ends 0 whatever the channel's status, so Test-ComputerSecureChannel asks.)
function Invoke-SvcSecureChannel([string]$Domain) {
    $ErrorActionPreference = 'Continue'
    for ($n = 1; $n -le 20; $n++) {
        $up = $false
        try { $up = [bool](Test-ComputerSecureChannel -ErrorAction Stop) } catch { }
        if ($up) { return @{ ok = $true; resets = $n - 1 } }
        $null = & nltest.exe "/sc_reset:$Domain" 2>&1
        Start-Sleep -Seconds 6
    }
    return @{ ok = $false; error = "the secure channel to $Domain did not come up within 2 min" }
}

function Invoke-Request($ReqPath) {
    $res = $null
    try {
        $req = [System.IO.File]::ReadAllText($ReqPath) | ConvertFrom-Json
        switch ([string]$req.action) {
            'mount' { $t = Set-MountLetter ([string]$req.letter) ([string]$req.reserved); $res = @{ ok = $true; letter = $t } }
            'run' {
                # gone before its program starts: one that restarts the machine is not run again
                # when the worker is back
                Remove-Item -LiteralPath $ReqPath -Force -ErrorAction SilentlyContinue
                $e = Start-SvcRun $req
                $e.req = $ReqPath
                $script:Going += $e
                Write-SvcLog "started $(Split-Path -Leaf $ReqPath)"
                return
            }
            'stop' {
                $on = @($script:Going | Where-Object { (Split-Path -Leaf $_.req) -eq ([string]$req.id + '.req.json') })
                foreach ($e in $on) { $e.stop = $true }
                $res = @{ ok = ($on.Count -gt 0); error = 'it does not run' }
            }
            'hello' { $res = @{ ok = $true } }
            'secure-channel' { $res = Invoke-SvcSecureChannel ([string]$req.domain) }
            default { $res = @{ ok = $false; error = "unknown action '$($req.action)'" } }
        }
    } catch {
        $res = @{ ok = $false; error = $_.Exception.Message }
    }
    Write-SvcAnswer $ReqPath $res
}

function Write-SvcAnswer([string]$ReqPath, $Res) {
    $resPath = $ReqPath -replace '\.req\.json$', '.res.json'
    try {
        # written under another name and renamed: lab.ps1 never reads half an answer
        [System.IO.File]::WriteAllText($resPath + '.tmp', ($Res | ConvertTo-Json -Compress))
        [System.IO.File]::Delete($resPath)
        [System.IO.File]::Move($resPath + '.tmp', $resPath)
    } catch { Write-SvcLog "write result failed: $($_.Exception.Message)" }
    try { if (Test-Path -LiteralPath $ReqPath) { Remove-Item -LiteralPath $ReqPath -Force } } catch { }
    Write-SvcLog "handled $(Split-Path -Leaf $ReqPath) -> ok=$($Res.ok)"
}

# Answer the requests whose programs have ended, or have had their time.
function Update-SvcRuns {
    foreach ($e in @($script:Going)) {
        try { $res = Get-SvcRunEnd $e } catch { $res = @{ ok = $false; error = $_.Exception.Message } }
        if ($res -eq $null) { continue }
        $script:Going = @($script:Going | Where-Object { $_.req -ne $e.req })
        Write-SvcAnswer $e.req $res
    }
}

# ---- the report channel for machines without COM1 (Windows on Arm) ---------------------------
# The lab user's agent may not open the virtio-serial port (only administrators and SYSTEM can);
# it drops its lines into C:\WTL\chan as <sortable>.line files, and this worker forwards them in
# order. Created only where there is no COM1, so x64 machines behave exactly as before.
$ChanDir = 'C:\WTL\chan'
$script:Chan = $null
$script:HasCom1 = $true
# one started beside the baked worker (-Queue) leaves the channel to it
if ($SvcDir -eq 'C:\WTL\svc') { try { $script:HasCom1 = @([System.IO.Ports.SerialPort]::GetPortNames()) -contains 'COM1' } catch { } }

function Open-SvcChannel {
    if (-not ('WtlNative.SvcChan' -as [type])) {
        Add-Type -Namespace WtlNative -Name SvcChan -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
public static extern Microsoft.Win32.SafeHandles.SafeFileHandle CreateFile(string name, uint access, uint share, IntPtr sa, uint disposition, uint flags, IntPtr template);
'@
    }
    # GENERIC_WRITE, no sharing, OPEN_EXISTING
    $h = [WtlNative.SvcChan]::CreateFile('\\.\Global\org.wintestlab.0', 0x40000000, 0, [IntPtr]::Zero, 3, 0, [IntPtr]::Zero)
    if ($h.IsInvalid) { $h.Dispose(); return $null }
    return (New-Object System.IO.FileStream($h, [System.IO.FileAccess]::Write, 1))
}

function Send-SvcSpool {
    $lines = @(Get-ChildItem -LiteralPath $ChanDir -Filter '*.line' -ErrorAction SilentlyContinue | Sort-Object Name)
    foreach ($f in $lines) {
        if ($script:Chan -eq $null) { $script:Chan = Open-SvcChannel; if ($script:Chan -eq $null) { return } }
        try {
            $b = [System.IO.File]::ReadAllBytes($f.FullName)
            $script:Chan.Write($b, 0, $b.Length)
            $script:Chan.Flush()
            Remove-Item -LiteralPath $f.FullName -Force
        } catch {
            try { $script:Chan.Close() } catch { }
            $script:Chan = $null
            return
        }
    }
}

# single instance on its queue
$mutexName = 'Global\WTL-Svc'
if ($SvcDir -ne 'C:\WTL\svc') { $mutexName += '-' + (Split-Path -Leaf $SvcDir) }
$mutex = New-Object System.Threading.Mutex($false, $mutexName)
try { if (-not $mutex.WaitOne(0)) { exit 0 } } catch [System.Threading.AbandonedMutexException] { }

if (-not (Test-Path $SvcDir)) { New-Item -ItemType Directory -Path $SvcDir -Force | Out-Null }
# which labsvc.ps1 serves this queue, for lab.ps1 to hold against the one it came with
try { [System.IO.File]::WriteAllText((Join-Path $SvcDir 'worker.ps1'), [System.IO.File]::ReadAllText($MyInvocation.MyCommand.Path)) } catch { }
Get-ChildItem -LiteralPath $SvcDir -Filter '*.in' -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
if (-not $script:HasCom1 -and -not (Test-Path $ChanDir)) {
    New-Item -ItemType Directory -Path $ChanDir -Force | Out-Null
    # the lab user writes its lines here (C:\WTL already grants Users modify)
}
Write-SvcLog "labsvc started as $([Security.Principal.WindowsIdentity]::GetCurrent().Name)"
while ($true) {
    try {
        if (-not $script:HasCom1) { Send-SvcSpool }
        $reqs = Get-ChildItem -LiteralPath $SvcDir -Filter '*.req.json' -ErrorAction SilentlyContinue | Sort-Object Name
        foreach ($r in $reqs) {
            # one that could not be deleted when its program started
            if (@($script:Going | Where-Object { $_.req -eq $r.FullName }).Count) { continue }
            Invoke-Request $r.FullName
        }
        Update-SvcRuns
    } catch { Write-SvcLog "loop error: $($_.Exception.Message)" }
    # the report spool needs a short tick; requests are fine with it too
    Start-Sleep -Milliseconds 200
}
