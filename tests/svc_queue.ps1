# svc_queue.ps1 - the files lab.ps1 and the SYSTEM worker (labsvc.ps1) talk through, without Windows.
#
#   pwsh -NoProfile -File tests/svc_queue.ps1 [ROOT]     (ROOT: a checkout, default this one)
#
# It also runs in Windows PowerShell on a lab machine, with guest/ and this file on a mounted folder.
#
# Runs the guest scripts' own functions and the worker's own loop, for guest/ and guest/2008/, in a
# temp folder in place of C:\WTL. Only what needs Windows (starting a program, COM1) is replaced, and
# the waits are cut to 1 ms. The large requests and answers take long enough to write that a reader
# which looks at once meets them half written, unless they are written under another name first.
# Exit 0 = all ok.
param([string]$Root = (Split-Path -Parent $PSScriptRoot))

$ErrorActionPreference = 'Stop'
$script:Bad = 0
$Tmp = Join-Path ([System.IO.Path]::GetTempPath()) ('wtl-svcq-' + [Guid]::NewGuid().ToString('N'))
$SvcDir = "$Tmp/svc"
$Large = 'x' * 1500000   # Windows PowerShell reads no JSON over 2 MB

function Test-That([string]$What, [bool]$Ok, [string]$Why = '') {
    if ($Ok) { Write-Host "ok   $What" } else { Write-Host "FAIL $What - $Why"; $script:Bad++ }
}

# The functions of a guest script, or with -Loop its endless loop, as text.
function Get-GuestCode([string]$File, [switch]$Loop) {
    $want = [System.Management.Automation.Language.FunctionDefinitionAst]
    if ($Loop) { $want = [System.Management.Automation.Language.WhileStatementAst] }
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($File, [ref]$null, [ref]$null)
    $text = ($ast.EndBlock.Statements | Where-Object { $_ -is $want } | ForEach-Object { $_.Extent.Text }) -join "`n"
    if (-not $text) { throw "nothing found in $File" }
    $text = $text.Replace('C:\WTL\', ($Tmp -replace '\\', '/') + '/')
    return ($text -replace 'Start-Sleep -Milliseconds \d+', 'Start-Sleep -Milliseconds 1') + "`n"
}

# Run $Code in the background; it sees $SvcDir, $Tmp and $Large.
function Start-Aside([string]$Code) {
    $ps = [System.Management.Automation.PowerShell]::Create()
    [void]$ps.AddScript("param(`$SvcDir, `$Tmp, `$Large)`n`$ErrorActionPreference = 'Stop'`n" + $Code).AddArgument($SvcDir).AddArgument($Tmp).AddArgument($Large)
    [void]$ps.BeginInvoke()
    return $ps
}

function Stop-Aside($Ps) {
    $Ps.Stop(); $Ps.Dispose()
    Remove-Item "$SvcDir/*" -Force
}

# A worker that reads each request the moment it appears and answers whether it was whole.
$StrictWorker = @'
while ($true) {
    foreach ($r in @(Get-ChildItem -LiteralPath $SvcDir -Filter '*.req.json')) {
        $why = ''
        try { if (([System.IO.File]::ReadAllText($r.FullName) | ConvertFrom-Json).action -ne 'run') { $why = 'an empty request' } } catch { $why = $_.Exception.Message }
        $res = $r.FullName -replace '\.req\.json$', '.res.json'
        [System.IO.File]::WriteAllText("$res.tmp", (@{ ok = ($why -eq ''); exit = 7; error = "met half a request: $why" } | ConvertTo-Json -Compress))
        # Windows deletes no open file: a request met half written goes once its writer is done
        while (Test-Path -LiteralPath $r.FullName) { try { [System.IO.File]::Delete($r.FullName) } catch { Start-Sleep -Milliseconds 1 } }
        [System.IO.File]::Move("$res.tmp", $res)
    }
}
'@

# The worker of a lab built by wtl 0.9.0 or older, slowed down: its answer has its own name while it
# is still being written - first closed to others, as Windows keeps it, then open but half there.
$OldWorker = @'
while ($true) {
    foreach ($r in @(Get-ChildItem -LiteralPath $SvcDir -Filter '*.req.json')) {
        $res = $r.FullName -replace '\.req\.json$', '.res.json'
        $f = [System.IO.File]::Open($res, 'Create', 'Write', 'None')
        $b = [System.Text.Encoding]::UTF8.GetBytes('{"ok":true,"ex')
        $f.Write($b, 0, $b.Length); $f.Flush(); Start-Sleep -Milliseconds 300; $f.Close()
        Start-Sleep -Milliseconds 300
        if (-not (Test-Path "$Tmp/broken")) { [System.IO.File]::AppendAllText($res, 'it":7,"secs":1}') }
        Remove-Item -LiteralPath $r.FullName -Force
    }
}
'@

# What stands in for Windows in the worker: a program that notes its run and exits 7; long.cmd
# runs until it is stopped. guest/2008 runs a program to its end, guest/ several side by side.
$FakeRun = @'
$script:HasCom1 = $true
$script:Going = @()
function Invoke-SvcRun($Req) {
    [System.IO.File]::AppendAllText("$Tmp/ran", 'x')
    $res = @{ ok = $true; exit = 7; secs = 0.1 }
    if ([string]$Req.path -eq 'large.cmd') { $res['error'] = $Large }
    return $res
}
function Start-SvcRun($Req) { return @{ req = ''; stop = $false; run = $Req } }
function Get-SvcRunEnd($E) {
    if ($E.stop) { return @{ ok = $true; stopped = $true; secs = 0.1 } }
    if ([string]$E.run.path -eq 'long.cmd') { return $null }
    return (Invoke-SvcRun $E.run)
}

'@

# The JSON writer of the 2008 scripts goes letter by letter, too slow for $Large.
$FastJson = "function ConvertTo-WtlJsonString([string]`$S) { return '`"' + `$S + '`"' }`n"

function Test-Queue([string]$Os) {
    [void](New-Item -ItemType Directory -Path $SvcDir, "$Tmp/run" -Force)
    $labsvc = (Get-GuestCode "$Root/$Os/labsvc.ps1") + $FastJson + $FakeRun + (Get-GuestCode "$Root/$Os/labsvc.ps1" -Loop)
    . ([scriptblock]::Create((Get-GuestCode "$Root/$Os/lab.ps1") + $FastJson))
    # what lab.ps1's functions find in the script around them
    $script:LabSlow = 1; $SvcStartS = 20; $SvcReadS = 5; $script:SvcAnswered = $false; $script:Told = @()
    $script:SvcOwn = $true; $script:ExecOn = @(); $LabTickChunks = 8
    function Send-LabPhase { }
    function Send-WtlEvent([string]$Name, $Pairs, [string]$Text) { if ($Name -eq 'LAB_EXEC_DONE') { $script:Told += "$Pairs $Text" } }
    function Get-LabRunEnv { return @{ LARGE = $Large } }
    function Resolve-LabRun { return @{ ok = $true; file = 'a.cmd'; cwd = '.'; argLine = '' } }

    $worker = Start-Aside $StrictWorker
    $wrong = @(foreach ($n in 1..5) { $res = Invoke-SvcRequest @{ action = 'run'; path = 'a.cmd'; args = $Large } 20; if (-not $res.ok) { $res.error } })
    Test-That "$Os`: lab.ps1's request is whole when it appears" ($wrong.Count -eq 0) $wrong[0]
    $exec = [bool](Get-Command Start-LabExec -ErrorAction SilentlyContinue)   # guest/2008 has no exec drive
    if ($exec) {
        $cfg = @{ machine = 'PC1' }
        foreach ($n in 1..5) { Start-LabExec $cfg ([pscustomobject]@{ id = "$n"; as_ = 'system'; path = 'a.cmd'; timeout = 20 }) }
        while ($script:ExecOn.Count) { foreach ($e in @($script:ExecOn)) { Update-LabExec $cfg $e }; Start-Sleep -Milliseconds 1 }
        $wrong = @($script:Told | Where-Object { $_ -notmatch ' exit 7 ' })
        Test-That "$Os`: so is the request of wtl exec" ($script:Told.Count -eq 5 -and $wrong.Count -eq 0) "$($wrong[0])"
    }
    Stop-Aside $worker

    $worker = Start-Aside $labsvc
    $open = [System.IO.FileMode]::Open; $read = [System.IO.FileAccess]::Read; $share = [System.IO.FileShare]'ReadWrite, Delete'
    $wrong = @(foreach ($n in 1..10) {
        $file = "$SvcDir/large$n"
        [System.IO.File]::WriteAllText("$file.tmp", '{"action":"run","path":"large.cmd"}')
        [System.IO.File]::SetAttributes("$file.tmp", 'Hidden')
        [System.IO.File]::Move("$file.tmp", "$file.req.json")
        [System.IO.File]::SetAttributes("$file.req.json", 'Normal')
        $until = [DateTime]::Now.AddSeconds(20)
        while (-not [System.IO.File]::Exists("$file.res.json") -and [DateTime]::Now -lt $until) { }
        # what is in it now, opened so that Windows never refuses it, not even while its rename ends
        try {
            $f = [System.IO.File]::Open("$file.res.json", $open, $read, $share)
            $size = $f.Length
            $b = New-Object byte[] $size
            for ($got = 0; $got -lt $size; $got += $more) { $more = $f.Read($b, $got, $size - $got); if ($more -eq 0) { break } }
            $f.Close()
            $res = [System.Text.Encoding]::UTF8.GetString($b) | ConvertFrom-Json
            if ($res.exit -ne 7) { "an answer of $size bytes $($res.error)" }
        } catch { $_.Exception.Message }
    })
    Test-That "$Os`: labsvc.ps1's answer is whole when it appears" ($wrong.Count -eq 0) $wrong[0]
    Stop-Aside $worker

    Remove-Item "$Tmp/ran" -Force
    $worker = Start-Aside $labsvc
    $wrong = @(foreach ($n in 1..100) { try { $res = Invoke-SvcRequest @{ action = 'run'; path = 'a.cmd' } 20; if ($res.exit -ne 7) { [string]$res.error } } catch { $_.Exception.Message } })
    $ran = (Get-Item "$Tmp/ran").Length
    Test-That "$Os`: 100 requests in a row are answered, each run once" ($wrong.Count -eq 0 -and $ran -eq 100) "$($wrong.Count) were not, $ran runs: $($wrong[0])"
    # the worker answers first and deletes the request after
    $until = [DateTime]::Now.AddSeconds(5)
    while (@(Get-ChildItem $SvcDir).Count -and [DateTime]::Now -lt $until) { Start-Sleep -Milliseconds 20 }
    Test-That "$Os`: nothing is left in the queue" (@(Get-ChildItem $SvcDir).Count -eq 0) "$(Get-ChildItem $SvcDir | Select-Object -First 1)"
    if ($exec) {
        $why = ''; $long = $null
        try {
            Write-SvcRequest "$SvcDir/long.req.json" @{ action = 'run'; path = 'long.cmd' }
            if ((Invoke-SvcRequest @{ action = 'run'; path = 'a.cmd' } 20).exit -ne 7) { $why = 'the second did not run' }
            if (Test-Path "$SvcDir/long.res.json") { $why = 'the first had ended' }
            if (-not (Invoke-SvcRequest @{ action = 'stop'; id = 'long' } 20).ok) { $why = 'the first was not found' }
            $until = [DateTime]::Now.AddSeconds(5)
            while (-not (Test-Path "$SvcDir/long.res.json") -and [DateTime]::Now -lt $until) { Start-Sleep -Milliseconds 20 }
            $long = Read-SvcResult "$SvcDir/long.res.json"
        } catch { $why = $_.Exception.Message }
        Test-That "$Os`: a program that runs on holds up no other, and stops when asked" (-not $why -and $long.stopped) $why
    }
    Stop-Aside $worker

    $worker = Start-Aside $OldWorker
    $res = $null; $why = ''
    try { $res = Invoke-SvcRequest @{ action = 'run'; path = 'a.cmd' } 20 } catch { $why = $_.Exception.Message }
    Test-That "$Os`: an older worker's answer is read once it is whole" ($res -ne $null -and $res.exit -eq 7) $why
    [System.IO.File]::WriteAllText("$Tmp/broken", 'x')
    $SvcReadS = 1; $why = 'it was taken'
    try { [void](Invoke-SvcRequest @{ action = 'run'; path = 'a.cmd' } 20) } catch { $why = $_.Exception.Message }
    Test-That "$Os`: an answer that never gets whole is an error that says so" ($why -like "the privileged worker's answer could not be read: *") $why
    Stop-Aside $worker
}

foreach ($os in 'guest', 'guest/2008') {
    try { Test-Queue $os } finally { if (Test-Path $Tmp) { Remove-Item $Tmp -Recurse -Force } }
}
if ($script:Bad) { Write-Host "$($script:Bad) FAILED"; exit 1 }
Write-Host 'svc_queue: OK'
exit 0
