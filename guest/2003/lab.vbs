' lab.vbs - win-test-lab lab, guest side, for Windows Server 2003 (VBScript, no PowerShell).
'
' Read from the control disc (\LAB\lab.vbs) and run by agent.vbs with ExecuteGlobal at every
' logon; it uses the agent's / common.vbs's SendEvent, JSON and LaunchText helpers. It continues
' where it left off (state in C:\WTL\lab-state.txt) and handles one standalone (workgroup)
' machine: no domain, no server roles, no lab LAN.
'
'   phase new:     the SYSTEM worker, the lab's local users and groups, the Administrator's lab
'                  password, the computer renamed to its machine key, automatic logon as the
'                  logon user -> LAB_JOINED, reboot
'   phase joined:  logged on as that user -> LAB_CLIENT_READY, then LAB_IDLE (0-state build) or
'                  the run's mounts and steps (LAB_MOUNT, LAB_STEP_START, OUTPUT, LAB_STEP,
'                  LAB_RUN_DONE)
'
' InvokeLab(labDir) returns "ready", "done" (steps ran), "reboot" or "fail".
' A step may run as "system" (via the SYSTEM worker) or as "logon" (this machine's logged-on
' user). Running a step as another lab user is not supported on Server 2003 yet.

Dim gLabStateFile, gLabWinlogon, gSlow, gSvcAnswered, gRunEnv
gLabStateFile = "C:\WTL\lab-state.txt"
gLabWinlogon = "HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\"
gSlow = 1
gSvcAnswered = False

' ---------------------------------------------------------------- state + small helpers

Function GetLabPhase()
  Dim t
  t = Trim(ReadText(gLabStateFile))
  If t = "" Then t = "new"
  GetLabPhase = t
End Function

Sub SetLabPhase(phase)
  WriteText gLabStateFile, phase
End Sub

Sub LabPhase(text)
  SendEvent "LAB_PHASE", Empty, text
End Sub

Sub SetLabAutoLogon(domain, user, password)
  SetRegStr gLabWinlogon & "AutoAdminLogon", "1"
  SetRegStr gLabWinlogon & "DefaultUserName", user
  SetRegStr gLabWinlogon & "DefaultDomainName", domain
  SetRegStr gLabWinlogon & "DefaultPassword", password
  DelReg gLabWinlogon & "AutoLogonCount"
End Sub

' lets the host power the machine off (ACPI) whoever is logged on, without waiting on programs
Sub SetShutdownFriendly()
  Dim hive, p
  SetRegDword "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System\ShutdownWithoutLogon", 1
  SetRegStr "HKCU\Control Panel\Desktop\AutoEndTasks", "1"
  ' new profiles (the lab's users) start from the Default User hive
  hive = ""
  For Each p In Array("C:\Documents and Settings\Default User\NTUSER.DAT", "C:\Users\Default\NTUSER.DAT")
    If gFso.FileExists(p) Then
      hive = p
      Exit For
    End If
  Next
  If hive <> "" Then
    RunLog "reg.exe load HKU\WTLDefault """ & hive & """"
    RunLog "reg.exe add ""HKU\WTLDefault\Control Panel\Desktop"" /v AutoEndTasks /t REG_SZ /d 1 /f"
    RunLog "reg.exe unload HKU\WTLDefault"
  End If
End Sub

' the agent runs as the logon user from now on: it writes its log and output under C:\WTL
Sub GrantUsersModify(dir)
  RunLog "echo y| cacls """ & dir & """ /T /E /G Users:C"
End Sub

' copy the worker + agent + library to their baked places, and make the worker start at every
' boot as SYSTEM (a scheduled task; Server 2003's schtasks has no /F and no /RL)
Sub RegisterSvc(labDir)
  Dim f, src, dst, tr, out, rc, ru, ok
  gStage = "registering the SYSTEM worker"
  For Each f In Array("labsvc.vbs", "agent.vbs", "common.vbs")
    src = labDir & "\" & f
    If gFso.FileExists(src) Then
      dst = gWtlDir & "\" & f
      gFso.CopyFile src, dst, True
      gFso.GetFile(dst).Attributes = 0
    End If
  Next
  tr = Chr(34) & "wscript.exe //B //Nologo " & gWtlDir & "\labsvc.vbs" & Chr(34)
  rc = RunCmd("schtasks.exe /Delete /TN WTL-Svc /F", out)
  ok = False
  For Each ru In Array("SYSTEM", "NT AUTHORITY\SYSTEM")
    If Not ok Then
      rc = RunCmd("schtasks.exe /Create /TN WTL-Svc /TR " & tr & " /SC ONSTART /RU " & Chr(34) & ru & Chr(34), out)
      If rc = 0 Then
        ok = True
      Else
        LabPhase "schtasks /Create (run as " & ru & ") exit=" & rc & " " & Trim(out)
      End If
    End If
  Next
  If Not ok Then Fail "could not register the SYSTEM worker task WTL-Svc"
  RunLog "schtasks.exe /Run /TN WTL-Svc"
End Sub

' ---------------------------------------------------------------- the machine

' the local Administrator gets the lab's admin_password (the image has the build one), and the
' next automatic logon uses it
Sub SetLocalAdmin(cfg)
  Dim pw, adm
  pw = JStr(cfg, "admin_password")
  If pw = "" Then Exit Sub
  gStage = "setting the Administrator password"
  Set adm = GetObject("WinNT://./Administrator,user")
  adm.SetPassword pw
  adm.SetInfo
  SetLabAutoLogon gNet.ComputerName, "Administrator", pw
End Sub

Function GetOrCreateGroup(comp, machine, g)
  Dim grp
  On Error Resume Next
  Set grp = GetObject("WinNT://" & machine & "/" & g & ",group")
  If Err.Number <> 0 Then
    Err.Clear
    Set grp = comp.Create("group", g)
    grp.SetInfo
  End If
  If Err.Number <> 0 Then
    On Error GoTo 0
    Fail "creating the local group " & g & " failed"
  End If
  On Error GoTo 0
  Set GetOrCreateGroup = grp
End Function

' the lab's users as local accounts in their local groups; a missing group is created and
' passwords never expire
Sub CreateLocalUsers(cfg)
  Dim users, i, u, name, pw, comp, usr, groups, j, g, grp, existing, machine, glist
  machine = gNet.ComputerName
  users = JArr(cfg, "users")
  Set comp = GetObject("WinNT://" & machine & ",computer")
  For i = 0 To UBound(users)
    Set u = users(i)
    name = JStr(u, "name")
    pw = JStr(u, "password")
    gStage = "creating the local user " & name
    existing = False
    On Error Resume Next
    Set usr = GetObject("WinNT://" & machine & "/" & name & ",user")
    If Err.Number = 0 Then existing = True
    Err.Clear
    On Error GoTo 0
    If Not existing Then Set usr = comp.Create("user", name)
    usr.SetPassword pw
    usr.SetInfo
    ' ADS_UF_DONT_EXPIRE_PASSWD
    On Error Resume Next
    usr.Put "UserFlags", (usr.Get("UserFlags") Or &H10000)
    usr.SetInfo
    If Err.Number <> 0 Then LabPhase "user " & name & ": could not set 'password never expires': " & Err.Description
    Err.Clear
    On Error GoTo 0
    groups = JArr(u, "groups")
    glist = ""
    For j = 0 To UBound(groups)
      g = CStr(groups(j))
      gStage = "adding " & name & " to the local group " & g
      Set grp = GetOrCreateGroup(comp, machine, g)
      On Error Resume Next
      grp.Add usr.ADsPath
      Err.Clear
      On Error GoTo 0
      glist = glist & ", " & g
    Next
    If glist <> "" Then glist = " in " & Mid(glist, 3)
    LabPhase "local user " & name & glist
  Next
End Sub

Sub RenameComputer(newName)
  Dim cs, rc
  gStage = "renaming the computer to " & newName
  For Each cs In GetObject("winmgmts:\\.\root\cimv2").ExecQuery("Select * From Win32_ComputerSystem")
    rc = cs.Rename(newName)
    If rc <> 0 Then Fail "renaming the computer to " & newName & " failed (Win32_ComputerSystem.Rename returned " & rc & ")"
  Next
End Sub

Function InvokeLabClient(cfg, labDir)
  Dim phase, user, pass, want, who, cs, wg
  If JStr(cfg, "mode") <> "workgroup" Then Fail "Windows Server 2003 machines run standalone (workgroup) labs only; this lab is an AD lab"
  If JBool(cfg, "lan") Then Fail "Windows Server 2003 machines run without a lab LAN (one machine per lab)"
  phase = GetLabPhase()
  ' the account this machine logs on as: its logon user, else Administrator, on this machine
  user = JStr(cfg, "logon_user")
  pass = JStr(cfg, "logon_password")
  If user = "" Then
    user = "Administrator"
    pass = JStr(cfg, "admin_password")
  End If
  ' the Windows computer name: lab.json's "hostname" (an environment's own, or the lab key)
  want = JStr(cfg, "hostname")
  If want = "" Then want = JStr(cfg, "machine")
  If want = "" Then want = gNet.ComputerName

  If phase = "new" Then
    If UBound(JArr(cfg, "roles")) >= 0 Or UBound(JArr(cfg, "features")) >= 0 Or UBound(JArr(cfg, "setup")) >= 0 Then
      Fail "Windows Server 2003 machines have no roles, features or setup scripts yet"
    End If
    EnsureFolder gWtlDir & "\run"
    EnsureFolder gWtlDir & "\svc"
    gStage = "making the machine shut down cleanly"
    SetShutdownFriendly
    gStage = "granting the Users group access to C:\WTL"
    GrantUsersModify gWtlDir
    RegisterSvc labDir
    SetLocalAdmin cfg
    CreateLocalUsers cfg
    If LCase(gNet.ComputerName) <> LCase(want) Then
      LabPhase "renaming this computer " & gNet.ComputerName & " -> " & want
      RenameComputer want
    End If
    gStage = "setting the automatic logon"
    SetLabAutoLogon want, user, pass
    SetLabPhase "joined"
    SendEvent "LAB_JOINED", Array("workgroup", want, "autologon", want & "\" & user), ""
    gSh.Run "shutdown.exe -r -t 0 -f", 0, False
    InvokeLabClient = "reboot"
    Exit Function
  End If

  who = gNet.UserDomain & "\" & gNet.UserName
  If LCase(gNet.UserDomain) <> LCase(want) Or LCase(gNet.UserName) <> LCase(user) Then
    Fail "logged on as " & who & ", expected " & want & "\" & user & " (automatic logon)"
  End If
  wg = ""
  For Each cs In GetObject("winmgmts:\\.\root\cimv2").ExecQuery("Select Workgroup, Domain From Win32_ComputerSystem")
    wg = cs.Workgroup & ""
    ' on a workgroup machine Domain holds the workgroup name when Workgroup is Null
    If wg = "" Then wg = cs.Domain & ""
  Next
  SendEvent "LAB_CLIENT_READY", Array("user", who, "workgroup", wg, "computer", gNet.ComputerName, "ip", JStr(cfg, "ip")), ""
  InvokeLabClient = "ready"
End Function

' ---------------------------------------------------------------- the SYSTEM worker (labsvc.vbs)

' Ask the worker to do something; returns its response (a Dictionary of key=value). Until it has
' answered once in this boot, a request may wait up to 900 s for the worker to start.
Function SvcCall(req, timeoutS)
  Dim id, reqPath, resPath, t0, told, res
  timeoutS = timeoutS * gSlow
  If Not gSvcAnswered Then
    If timeoutS < 900 * gSlow Then timeoutS = 900 * gSlow
  End If
  EnsureFolder gWtlDir & "\svc"
  id = gFso.GetBaseName(gFso.GetTempName())
  reqPath = gWtlDir & "\svc\" & id & ".req"
  resPath = gWtlDir & "\svc\" & id & ".res"
  KvWrite reqPath, req
  t0 = Timer
  told = False
  Do While Not gFso.FileExists(resPath)
    If Elapsed(t0) >= timeoutS Then Fail "the privileged worker did not answer within " & timeoutS & "s (is WTL-Svc running?)"
    If Not gSvcAnswered And Not told And Elapsed(t0) >= 30 Then
      LabPhase "waiting for the SYSTEM worker (WTL-Svc) to start"
      told = True
    End If
    WScript.Sleep 300
  Loop
  WScript.Sleep 100
  Set res = KvParse(ReadText(resPath))
  DeleteIf resPath
  gSvcAnswered = True
  Set SvcCall = res
End Function

' give each mounted disc its fixed drive letter (needs privilege, so the worker does it)
Sub SetLabMounts(mounts)
  Dim i, m, letter, req, res
  For i = 0 To UBound(mounts)
    Set m = mounts(i)
    letter = UCase(JStr(m, "letter"))
    gStage = "mounting " & letter & ":"
    Set req = NewDict()
    req("action") = "mount"
    req("letter") = letter
    Set res = SvcCall(req, 120)
    If res("ok") <> "1" Then Fail "mount " & letter & ": failed: " & res("error")
    SendEvent "LAB_MOUNT", Array("letter", res("letter"), "host", JStr(m, "host")), ""
  Next
End Sub

' ---------------------------------------------------------------- output while a step runs
'
' A step's stdout and stderr go to files; about once a second what a file has grown by is sent
' as OUTPUT chunks (seq rising from 0 per stream, never sent again), and once the program ended
' one OUTPUT_END. A file the program still writes may refuse to be opened: then a copy of it is
' read, and when that fails too, the rest waits for the end of the step. A tick reads nothing
' when the file has not grown, or is too big to load while the program runs. (Here, not in
' common.vbs: an older 0 state has an older common.vbs baked in.)

' A file bigger than this is only read once the step ended (the whole file is loaded).
Const LabLiveMax = 4194304

' A stream: the file PATH, sent as stream NAME. hold: no chunks until the end of the step. old:
' an old file of the same name could not be deleted (it is held too).
Function NewLabStream(path, streamName)
  Dim d
  Set d = NewDict()
  d("path") = path
  d("name") = streamName
  d("off") = 0
  d("seq") = 0
  d("total") = 0
  d("hold") = False
  d("old") = False
  d("oldd") = Empty
  d("olds") = -1
  Set NewLabStream = d
End Function

' Delete an earlier run's file of stream S; when it stays, hold the stream.
Sub ClearLabStream(s)
  Dim f
  DeleteIf s("path")
  If gFso.FileExists(s("path")) Then
    s("hold") = True
    s("old") = True
    ' what the old file looked like, so a file the worker replaced is told apart
    On Error Resume Next
    Set f = gFso.GetFile(s("path"))
    If Err.Number = 0 Then
      s("oldd") = f.DateLastModified
      s("olds") = f.Size
    End If
    Err.Clear
    On Error GoTo 0
  End If
End Sub

' An old file of stream S that is gone or changed since ClearLabStream: the worker took the
' request and deleted it, so the file is this run's. (Before any answer, at the deadline.)
Sub UpdateLabStreamOld(s)
  Dim f, gone
  If Not s("old") Or IsEmpty(s("oldd")) Then Exit Sub
  gone = True
  On Error Resume Next
  Set f = gFso.GetFile(s("path"))
  If Err.Number = 0 Then gone = (f.DateLastModified <> s("oldd") Or f.Size <> s("olds"))
  Err.Clear
  On Error GoTo 0
  If gone Then s("old") = False
End Sub

' The file PATH loaded into a binary ADODB.Stream, else through a copy of it; Nothing when
' neither can be read now.
Function OpenLabStreamFile(path)
  Dim st, snap
  Set OpenLabStreamFile = Nothing
  On Error Resume Next
  Set st = CreateObject("ADODB.Stream")
  st.Type = 1
  st.Open
  st.LoadFromFile path
  If Err.Number = 0 Then
    Set OpenLabStreamFile = st
  Else
    Err.Clear
    st.Close
    Err.Clear
    snap = path & ".snap"
    gFso.CopyFile path, snap, True
    If Err.Number = 0 Then
      Set st = CreateObject("ADODB.Stream")
      st.Type = 1
      st.Open
      st.LoadFromFile snap
      If Err.Number = 0 Then Set OpenLabStreamFile = st
      Err.Clear
    End If
    ' the copy goes at once (its data is in memory): it holds no disk space while the step runs
    DeleteIf snap
  End If
  Err.Clear
  On Error GoTo 0
End Function

' Send what the file of stream S has grown by as OUTPUT chunks (at most 64 while the program
' runs, so its waits stay on time); with FINAL all of it up to 262144 bytes, then OUTPUT_END.
Sub SendLabStream(s, final)
  Dim limit, st, total, doc, el, bytes, b64, want, sent, truncated, size
  limit = 262144
  If Not final Then
    If s("hold") Or s("off") >= limit Then Exit Sub
    ' the size first, which is cheap: a file too big to load now waits for the end of the step
    size = -1
    On Error Resume Next
    size = gFso.GetFile(s("path")).Size
    Err.Clear
    On Error GoTo 0
    If size > LabLiveMax Then
      s("hold") = True
      Exit Sub
    End If
    ' no skip when the size has not grown: it lags while the program still writes the file
  End If
  If gFso.FileExists(s("path")) Then
    Set st = OpenLabStreamFile(s("path"))
    ' neither the file nor a copy could be read: the rest waits for the end of the step
    If st Is Nothing And Not final Then s("hold") = True
    If Not st Is Nothing Then
      On Error Resume Next
      total = st.Size
      If Err.Number = 0 Then s("total") = total Else total = 0
      ' the size above lagged: this was the last read before the end of the step
      If Not final And total > LabLiveMax Then s("hold") = True
      If s("off") < total And s("off") < limit Then
        st.Position = s("off")
        Set doc = CreateObject("MSXML2.DOMDocument")
        Set el = doc.createElement("b")
        el.dataType = "bin.base64"
        sent = 0
        Do While Err.Number = 0 And s("off") < total And s("off") < limit
          If Not final And sent >= 64 Then Exit Do
          want = 768
          If limit - s("off") < want Then want = limit - s("off")
          bytes = Null
          bytes = st.Read(want)
          If Err.Number <> 0 Or IsNull(bytes) Then Exit Do
          el.nodeTypedValue = bytes
          If Err.Number <> 0 Then Exit Do
          b64 = Replace(Replace(el.Text, vbCr, ""), vbLf, "")
          SendEvent "OUTPUT", Array("stream", s("name"), "seq", s("seq")), b64
          s("seq") = s("seq") + 1
          s("off") = s("off") + UBound(bytes) + 1
          sent = sent + 1
        Loop
      End If
      st.Close
      Err.Clear
      On Error GoTo 0
    End If
  End If
  If final Then
    DeleteIf s("path") & ".snap"
    truncated = 0
    If s("total") > s("off") Then truncated = 1
    SendEvent "OUTPUT_END", Array("stream", s("name"), "bytes", s("total"), "sent", s("off"), "truncated", truncated), ""
  End If
End Sub

' common.vbs's RunProgram, with the output of the streams OUTS / ERRS sent while it runs.
' Returns "exit", "timeout" (killed), "running" (KEEP: left running past the deadline) or "fail"
' (ERRMSG says why).
Function LabRunProgram(tag, path, args, cwd, outS, errS, timeoutS, keep, ByRef exitCode, ByRef secs, ByRef errMsg)
  Dim q, wrap, rcF, txt, p, t0, tick, state, rcText
  q = Chr(34)
  EnsureFolder gWtlDir & "\run"
  wrap = gWtlDir & "\run\" & tag & ".cmd"
  rcF = gWtlDir & "\run\" & tag & ".rc"
  ClearLabStream outS
  ClearLabStream errS
  DeleteIf rcF
  txt = "@echo off" & vbCrLf
  ' a SYSTEM task on Server 2003 has no USERNAME / USERDOMAIN; newer Windows gives it COMPUTER$ / WORKGROUP
  txt = txt & "if " & q & "%USERNAME%" & q & "==" & q & q & " set USERNAME=%COMPUTERNAME%$" & vbCrLf
  txt = txt & "if " & q & "%USERDOMAIN%" & q & "==" & q & q & " set USERDOMAIN=WORKGROUP" & vbCrLf
  If cwd <> "" Then
    If gFso.FolderExists(cwd) Then txt = txt & "cd /d " & q & cwd & q & vbCrLf
  End If
  txt = txt & LaunchText(path, args) & " > " & q & outS("path") & q & " 2> " & q & errS("path") & q & " < nul" & vbCrLf
  ' (a space before ">": "echo 0> file" would redirect handle 0 and write nothing)
  txt = txt & "echo %errorlevel% > " & q & rcF & ".tmp" & q & vbCrLf
  txt = txt & "move /y " & q & rcF & ".tmp" & q & " " & q & rcF & q & " > nul" & vbCrLf
  WriteText wrap, txt
  exitCode = -1
  secs = 0
  errMsg = ""
  t0 = Timer
  On Error Resume Next
  Set p = gSh.Exec("cmd.exe /d /c " & wrap)
  If Err.Number <> 0 Then
    errMsg = Err.Description
    Err.Clear
    On Error GoTo 0
    LabRunProgram = "fail"
    Exit Function
  End If
  On Error GoTo 0
  state = ""
  tick = Timer
  Do
    If gFso.FileExists(rcF) Then
      state = "exit"
      Exit Do
    End If
    If p.Status <> 0 Then
      WScript.Sleep 300
      If gFso.FileExists(rcF) Then
        state = "exit"
      Else
        state = "fail"
        errMsg = "the step's command shell ended without reporting an exit code"
      End If
      Exit Do
    End If
    If Elapsed(t0) >= timeoutS Then
      state = "timeout"
      Exit Do
    End If
    If Elapsed(tick) >= 1 Then
      SendLabStream outS, False
      SendLabStream errS, False
      tick = Timer
    End If
    WScript.Sleep 250
  Loop
  secs = Round(Elapsed(t0), 1)
  If state = "exit" Then
    rcText = Trim(ReadText(rcF))
    If IsNumeric(rcText) Then exitCode = CLng(rcText)
    LabRunProgram = "exit"
  ElseIf state = "timeout" Then
    If keep Then
      LabRunProgram = "running"
    Else
      KillTree p
      WScript.Sleep 1000
      LabRunProgram = "timeout"
    End If
  Else
    LabRunProgram = "fail"
  End If
End Function

' SvcCall for a step: the same waits and answer, with the output of the streams OUTS / ERRS
' sent while the worker runs it.
Function SvcRunStep(req, timeoutS, outS, errS)
  Dim id, reqPath, resPath, t0, tick, told, res
  timeoutS = timeoutS * gSlow
  If Not gSvcAnswered Then
    If timeoutS < 900 * gSlow Then timeoutS = 900 * gSlow
  End If
  EnsureFolder gWtlDir & "\svc"
  ' the worker deletes the old files only when it takes the request: until then they would be sent
  ClearLabStream outS
  ClearLabStream errS
  id = gFso.GetBaseName(gFso.GetTempName())
  reqPath = gWtlDir & "\svc\" & id & ".req"
  resPath = gWtlDir & "\svc\" & id & ".res"
  KvWrite reqPath, req
  t0 = Timer
  tick = Timer
  told = False
  Do While Not gFso.FileExists(resPath)
    If Elapsed(t0) >= timeoutS Then
      ' an old file is still the earlier run's unless the worker replaced it: then it is sent
      UpdateLabStreamOld outS
      UpdateLabStreamOld errS
      If Not outS("old") Then SendLabStream outS, True
      If Not errS("old") Then SendLabStream errS, True
      Fail "the privileged worker did not answer within " & timeoutS & "s (is WTL-Svc running?)"
    End If
    If Not gSvcAnswered And Not told And Elapsed(t0) >= 30 Then
      LabPhase "waiting for the SYSTEM worker (WTL-Svc) to start"
      told = True
    End If
    If Elapsed(tick) >= 1 Then
      SendLabStream outS, False
      SendLabStream errS, False
      tick = Timer
    End If
    WScript.Sleep 300
  Loop
  WScript.Sleep 100
  Set res = KvParse(ReadText(resPath))
  DeleteIf resPath
  gSvcAnswered = True
  Set SvcRunStep = res
End Function

' ---------------------------------------------------------------- run steps

' Run one step. as_ is "system" (the SYSTEM worker) or "logon" (this machine's logged-on user,
' here in this session). Reports LAB_STEP_START machine= as= n= script= timeout= first, then
' the step's OUTPUT lines while it runs, then LAB_STEP machine= as= n= script= exit= [secs=].
Sub RunLabStep(machine, n, s, timeoutS)
  Dim as_, path, argsLine, keep, runDir, outF, errF, outS, errS, cwd, req, res, state, exitCode, secs, errMsg, k
  as_ = JStr(s, "as_")
  If as_ = "" Then as_ = JStr(s, "as")
  path = JStr(s, "path")
  argsLine = JStr(s, "args")
  keep = JBool(s, "keep_running")
  ' before anything that can fail: the host then knows which step was running
  SendEvent "LAB_STEP_START", Array("machine", machine, "as", as_, "n", n, "script", path, "timeout", timeoutS), ""
  runDir = gWtlDir & "\run"
  EnsureFolder runDir
  outF = runDir & "\step" & n & ".out"
  errF = runDir & "\step" & n & ".err"
  Set outS = NewLabStream(outF, "step" & n & "out")
  Set errS = NewLabStream(errF, "step" & n & "err")
  cwd = gFso.GetParentFolderName(path)
  gStage = "step " & n & " (" & path & ")"
  exitCode = -1
  secs = 0
  errMsg = ""
  If as_ = "user" Then
    state = "fail"
    errMsg = "running a step as another user is not supported on Windows Server 2003 yet (use system or the logon user)"
  ElseIf as_ = "logon" Then
    state = LabRunProgram("step" & n, path, argsLine, cwd, outS, errS, timeoutS, keep, exitCode, secs, errMsg)
  Else
    Set req = NewDict()
    req("action") = "run"
    req("path") = path
    req("args") = argsLine
    req("cwd") = cwd
    req("timeout") = CStr(timeoutS)
    req("out") = outF
    req("err") = errF
    If keep Then req("keep_running") = "1" Else req("keep_running") = "0"
    ' the run's vars, for the worker to set in the program's environment
    For Each k In gRunEnv.Keys
      req("env." & k) = gRunEnv(k)
    Next
    Set res = SvcRunStep(req, timeoutS + 60, outS, errS)
    If res("ok") <> "1" Then
      state = "fail"
      errMsg = res("error")
    ElseIf res("running") = "1" Then
      state = "running"
      secs = res("secs")
    ElseIf res("timed_out") = "1" Then
      state = "timeout"
      secs = res("secs")
    Else
      state = "exit"
      exitCode = CLng(res("exit"))
      secs = res("secs")
    End If
  End If
  If state = "fail" Then
    ' a program that did not start has no output; anything already sent is ended
    If outS("seq") > 0 Then SendLabStream outS, True
    If errS("seq") > 0 Then SendLabStream errS, True
    SendEvent "LAB_STEP", Array("machine", machine, "as", as_, "n", n, "script", path, "exit", "launchfail"), errMsg
    Exit Sub
  End If
  SendLabStream outS, True
  SendLabStream errS, True
  If state = "running" Then
    SendEvent "LAB_STEP", Array("machine", machine, "as", as_, "n", n, "script", path, "exit", "running", "secs", SecsText(secs)), ""
  ElseIf state = "timeout" Then
    SendEvent "LAB_STEP", Array("machine", machine, "as", as_, "n", n, "script", path, "exit", "timeout", "secs", SecsText(secs)), ""
  Else
    SendEvent "LAB_STEP", Array("machine", machine, "as", as_, "n", n, "script", path, "exit", exitCode, "secs", SecsText(secs)), ""
  End If
End Sub

Function InvokeLabSteps(cfg)
  Dim run, steps, machine, defWait, i, s, stepWait, n, pe, k, doneF, f
  Set run = cfg.Item("run")
  machine = JStr(cfg, "machine")
  steps = JArr(run, "steps")
  defWait = JInt(run, "wait", 60)
  SetLabMounts JArr(run, "mounts")
  ' a run whose steps already ran (the machine rebooted, or was started again with the same
  ' control disc): its mounts are set again, its steps do not run twice
  doneF = LabRunDoneFile(run)
  If doneF <> "" Then
    If gFso.FileExists(doneF) Then
      SendEvent "LAB_RUN_DONE", Array("machine", machine, "steps", 0), "the steps of this run already ran"
      InvokeLabSteps = "done"
      Exit Function
    End If
  End If
  ' the run's vars, in the environment of every step started here (the logged-on user's); the
  ' SYSTEM worker gets them with each request. (Set here, not with a common.vbs helper: an older
  ' 0 state has an older common.vbs baked in.)
  Set gRunEnv = NewDict()
  If JHas(run, "env") Then
    If IsObject(run.Item("env")) Then Set gRunEnv = run.Item("env")
  End If
  Set pe = gSh.Environment("PROCESS")
  For Each k In gRunEnv.Keys
    pe(k) = CStr(gRunEnv(k))
  Next
  n = 0
  For i = 0 To UBound(steps)
    Set s = steps(i)
    n = n + 1
    stepWait = JInt(s, "wait", defWait)
    RunLabStep machine, n, s, stepWait
  Next
  SendEvent "LAB_RUN_DONE", Array("machine", machine, "steps", n), ""
  If doneF <> "" Then
    On Error Resume Next
    Set f = gFso.CreateTextFile(doneF, True)
    f.WriteLine CStr(Now)
    f.Close
    On Error GoTo 0
  End If
  InvokeLabSteps = "done"
End Function

' C:\WTL\run\<run id>.done: written once a run's steps ran; "" for a run without an id.
Function LabRunDoneFile(run)
  Dim id, re
  LabRunDoneFile = ""
  id = JStr(run, "id")
  If id = "" Then Exit Function
  Set re = New RegExp
  re.Pattern = "^[A-Za-z0-9._-]+$"
  If Not re.Test(id) Then Exit Function
  If Not gFso.FolderExists("C:\WTL\run") Then
    On Error Resume Next
    gFso.CreateFolder "C:\WTL\run"
    On Error GoTo 0
  End If
  LabRunDoneFile = "C:\WTL\run\" & id & ".done"
End Function

' ---------------------------------------------------------------- renames

' The boot that renames an environment's machine (wtl up LAB --new --rename; the disc's "rename":
' from, to). rename.vbs (on this disc) renames it as SYSTEM through the worker, points the
' automatic logon (COMPUTER\user) at the new name and reboots; on the next logon LAB_RENAMED.
' Returns "renamed" (go on as on any boot) or "reboot".
Function InvokeLabRename(cfg, labDir)
  Dim rn, toName, req, res, runDir
  Set rn = cfg.Item("rename")
  toName = JStr(rn, "to")
  If LCase(gNet.ComputerName) <> LCase(toName) Then
    LabPhase "renaming this computer " & gNet.ComputerName & " -> " & toName
    runDir = gWtlDir & "\run"
    EnsureFolder runDir
    Set req = NewDict()
    req("action") = "run"
    req("path") = labDir & "\rename.vbs"
    req("args") = Chr(34) & toName & Chr(34)
    req("cwd") = runDir
    req("timeout") = "300"
    req("out") = runDir & "\rename.out"
    req("err") = runDir & "\rename.err"
    req("keep_running") = "0"
    Set res = SvcCall(req, 400)
    If res("ok") <> "1" Then Fail "renaming to " & toName & ": " & res("error")
    If res("exit") <> "0" Then Fail "renaming to " & toName & ": rename.vbs exited " & res("exit")
    SendEvent "LAB_REBOOT", Array("phase", "rename"), ""
    InvokeLabRename = "reboot"
    Exit Function
  End If
  SendEvent "LAB_RENAMED", Array("machine", JStr(cfg, "machine"), "from", JStr(rn, "from"), "to", gNet.ComputerName), ""
  InvokeLabRename = "renamed"
End Function

Function InvokeLabMulti(cfg, labDir)
  Dim r
  If JStr(cfg, "role") <> "member" Then Fail "Windows Server 2003 machines cannot have the role '" & JStr(cfg, "role") & "' yet"
  ' the boot that renames an environment's machine: first the rename, then as on any boot
  If JHas(cfg, "rename") Then
    If IsObject(cfg.Item("rename")) Then
      r = InvokeLabRename(cfg, labDir)
      If r <> "renamed" Then
        InvokeLabMulti = r
        Exit Function
      End If
    End If
  End If
  r = InvokeLabClient(cfg, labDir)
  If r <> "ready" Then
    InvokeLabMulti = r
    Exit Function
  End If
  ' the 0-state build: the finished machine is frozen; the host powers it off (ACPI)
  If JBool(cfg, "shutdown_when_ready") Then
    SendEvent "LAB_IDLE", Empty, ""
    InvokeLabMulti = "reboot"
    Exit Function
  End If
  If JHas(cfg, "run") Then
    If IsObject(cfg.Item("run")) Then
      InvokeLabMulti = InvokeLabSteps(cfg)
      Exit Function
    End If
  End If
  InvokeLabMulti = "ready"
End Function

' ================================================================ entry

Function InvokeLab(labDir)
  Dim cfg, r, msg
  r = "fail"
  On Error Resume Next
  gStage = "reading lab.json"
  Set cfg = JsonParse(ReadText(labDir & "\lab.json"))
  If Err.Number = 0 Then
    SendEvent "LAB_START", Array("role", JStr(cfg, "role"), "phase", GetLabPhase(), "user", gNet.UserDomain & "\" & gNet.UserName), ""
    If JStr(cfg, "fmt") <> "multi" Then Fail "lab.json fmt '" & JStr(cfg, "fmt") & "' is not supported (this lab.vbs reads fmt=multi; rebuild with the current lab)"
  End If
  If Err.Number = 0 Then
    If JInt(cfg, "slow", 1) > 1 Then gSlow = JInt(cfg, "slow", 1)
    r = InvokeLabMulti(cfg, labDir)
  End If
  If Err.Number <> 0 Then
    msg = Err.Description & " (0x" & Hex(Err.Number) & ") at: " & gStage
    Err.Clear
    On Error GoTo 0
    SendEvent "LAB_FAIL", Empty, msg
    InvokeLab = "fail"
  Else
    InvokeLab = r
  End If
End Function
