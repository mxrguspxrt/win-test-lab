# lab.ps1 - win-test-lab AD lab, guest side.
#
# PowerShell 4.0 compatible (Server 2012 R2 baseline). No PS5+ features.
# Dot-sourced by agent.ps1 when a CD has \LAB\lab.ps1 + \LAB\lab.json (the control disc the
# host's `wtl` writes for each machine); uses the agent's Send-WtlEvent. Runs at every logon
# and continues where it left off:
#
#   role dc:      rename to the machine key -> reboot -> static IP on the lab NIC -> AD DS
#                 role + new forest -> reboot -> (LAB\Administrator) users + groups
#                 -> WTL LAB_DC_READY [-> its own run steps]
#   role member:  static IP, DNS = DC -> wait for the DC -> join the domain and rename to the
#                 machine key, autologon = its logon user -> reboot -> (logged on as e.g.
#                 LAB\student1) WTL LAB_CLIENT_READY [-> its run steps]
#
# Invoke-Lab LABDIR -> 'ready' (agent continues with the job) | 'reboot' | 'fail'
# State: C:\WTL\lab-state.json {"phase": "new|promoted|ready|joined"}.
# Every command's output is swallowed: a PowerShell function returns everything it emits.

$LabStateFile = 'C:\WTL\lab-state.json'
$LabWinlogon  = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'

function Get-LabPhase {
    if (Test-Path -LiteralPath $LabStateFile) {
        try { return [string](([System.IO.File]::ReadAllText($LabStateFile) | ConvertFrom-Json).phase) } catch { }
    }
    return 'new'
}

function Set-LabPhase([string]$Phase) {
    [System.IO.File]::WriteAllText($LabStateFile, ('{"phase": "' + $Phase + '", "at": "' + (Get-Date).ToString('s') + '"}'))
}

function Send-LabPhase([string]$Text) { Send-WtlEvent 'LAB_PHASE' @() $Text }

# The Windows computer name this machine should have: lab.json's "hostname" (the lab key, the lab
# file's "hostname", or an environment's own), else its key ("machine") from an older wtl.
function Get-LabHostname($Cfg) {
    $h = [string]$Cfg.hostname
    if ($h) { return $h }
    return [string]$Cfg.machine
}

# multi-machine labs only: rename this Windows box to its computer name (Get-LabHostname) and reboot.
# Returns $true if a rename+reboot was started (caller should stop and let the reboot happen), $false
# if the name already matches or no machine key is set.
function Rename-LabComputer($Cfg) {
    $want = Get-LabHostname $Cfg
    if (-not $want -or $env:COMPUTERNAME -eq $want) { return $false }
    Set-LabShutdownFriendly
    Send-LabPhase "renaming this computer $env:COMPUTERNAME -> $want, then reboot"
    Rename-Computer -NewName $want -Force -ErrorAction Stop
    Send-WtlEvent 'LAB_REBOOT' @('phase', 'rename')
    Restart-Computer -Force
    return $true
}

function ConvertTo-LabSecure([string]$Text) { return (ConvertTo-SecureString $Text -AsPlainText -Force) }

function Invoke-LabNative([string]$Exe, [string[]]$Arguments) {
    $ErrorActionPreference = 'Continue'
    $out = & $Exe @Arguments 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) { Send-LabPhase ("$Exe " + ($Arguments -join ' ') + " exit=$LASTEXITCODE " + $out.Trim()) }
}

# Winlogon takes the autologon password from the LSA secret "DefaultPassword" before the registry
# value; Windows Setup's <AutoLogon> stored the Administrator password there.
$LabLsaSource = @'
using System;
using System.Runtime.InteropServices;
public static class WtlLsa {
    [StructLayout(LayoutKind.Sequential)]
    struct LSA_UNICODE_STRING { public ushort Length; public ushort MaximumLength; public IntPtr Buffer; }
    [StructLayout(LayoutKind.Sequential)]
    struct LSA_OBJECT_ATTRIBUTES { public int Length; public IntPtr RootDirectory; public IntPtr ObjectName; public uint Attributes; public IntPtr SecurityDescriptor; public IntPtr SecurityQualityOfService; }
    [DllImport("advapi32.dll")] static extern uint LsaOpenPolicy(IntPtr systemName, ref LSA_OBJECT_ATTRIBUTES attrs, uint access, out IntPtr handle);
    [DllImport("advapi32.dll")] static extern uint LsaStorePrivateData(IntPtr handle, ref LSA_UNICODE_STRING key, ref LSA_UNICODE_STRING data);
    [DllImport("advapi32.dll")] static extern uint LsaClose(IntPtr handle);
    [DllImport("advapi32.dll")] static extern uint LsaNtStatusToWinError(uint status);
    static LSA_UNICODE_STRING Str(string s) {
        LSA_UNICODE_STRING u = new LSA_UNICODE_STRING();
        u.Buffer = Marshal.StringToHGlobalUni(s);
        u.Length = (ushort)(s.Length * 2);
        u.MaximumLength = (ushort)(s.Length * 2 + 2);
        return u;
    }
    public static uint Store(string key, string value) {
        LSA_OBJECT_ATTRIBUTES oa = new LSA_OBJECT_ATTRIBUTES();
        oa.Length = Marshal.SizeOf(typeof(LSA_OBJECT_ATTRIBUTES));
        IntPtr h;
        uint st = LsaOpenPolicy(IntPtr.Zero, ref oa, 0x000F0FFF, out h);
        if (st != 0) return LsaNtStatusToWinError(st);
        LSA_UNICODE_STRING k = Str(key), v = Str(value);
        try { st = LsaStorePrivateData(h, ref k, ref v); }
        finally { Marshal.FreeHGlobal(k.Buffer); Marshal.FreeHGlobal(v.Buffer); LsaClose(h); }
        return LsaNtStatusToWinError(st);
    }
}
'@

function Set-LabAutoLogon([string]$Domain, [string]$User, [string]$Password) {
    Set-ItemProperty -Path $LabWinlogon -Name 'AutoAdminLogon' -Value '1'
    Set-ItemProperty -Path $LabWinlogon -Name 'DefaultUserName' -Value $User
    Set-ItemProperty -Path $LabWinlogon -Name 'DefaultDomainName' -Value $Domain
    Set-ItemProperty -Path $LabWinlogon -Name 'DefaultPassword' -Value $Password
    Remove-ItemProperty -Path $LabWinlogon -Name 'AutoLogonCount' -ErrorAction SilentlyContinue
    if (-not ('WtlLsa' -as [type])) { Add-Type -TypeDefinition $LabLsaSource }
    $rc = [WtlLsa]::Store('DefaultPassword', $Password)
    if ($rc -ne 0) { throw "storing the autologon password in the LSA failed (error $rc)" }
}

# lets the host power the VM off (QMP system_powerdown) whoever is logged on, without waiting on apps
function Set-LabShutdownFriendly {
    $sys = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
    if (-not (Test-Path $sys)) { New-Item -Path $sys -Force | Out-Null }
    New-ItemProperty -Path $sys -Name 'ShutdownWithoutLogon' -Value 1 -PropertyType DWord -Force | Out-Null
    New-ItemProperty -Path 'HKCU:\Control Panel\Desktop' -Name 'AutoEndTasks' -Value '1' -PropertyType String -Force | Out-Null
    # new profiles (the domain user) start from the Default user hive
    Invoke-LabNative 'reg.exe' @('load', 'HKU\WTLDefault', 'C:\Users\Default\NTUSER.DAT')
    Invoke-LabNative 'reg.exe' @('add', 'HKU\WTLDefault\Control Panel\Desktop', '/v', 'AutoEndTasks', '/t', 'REG_SZ', '/d', '1', '/f')
    [GC]::Collect()
    Invoke-LabNative 'reg.exe' @('unload', 'HKU\WTLDefault')
}

function Get-LabAdapter([string]$Mac) {
    $want = $Mac.ToUpper().Replace(':', '-')
    $deadline = (Get-Date).AddMinutes(3)
    while ($true) {
        $a = Get-NetAdapter -ErrorAction SilentlyContinue | Where-Object { $_.MacAddress -eq $want } | Select-Object -First 1
        if ($a) { return $a }
        if ((Get-Date) -ge $deadline) { throw "no network adapter with MAC $Mac" }
        Start-Sleep -Seconds 3
    }
}

# static IP on the lab NIC. In an AD lab every adapter uses the DC for DNS and registers nothing
# but the lab IP; in a workgroup the NAT adapter keeps its DHCP DNS. No lab NIC (a single
# workgroup machine): nothing to do.
function Set-LabNetwork($Cfg) {
    if (-not $Cfg.lan) { return }
    $a = Get-LabAdapter ([string]$Cfg.lan_mac)
    $if = $a.ifIndex
    try { Rename-NetAdapter -Name $a.Name -NewName 'LAB' -ErrorAction Stop } catch { }
    $have = @(Get-NetIPAddress -InterfaceIndex $if -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.IPAddress -eq $Cfg.ip })
    if ($have.Count -eq 0) {
        Set-NetIPInterface -InterfaceIndex $if -Dhcp Disabled -ErrorAction SilentlyContinue
        Get-NetIPAddress -InterfaceIndex $if -AddressFamily IPv4 -ErrorAction SilentlyContinue | Remove-NetIPAddress -Confirm:$false -ErrorAction SilentlyContinue
        New-NetIPAddress -InterfaceIndex $if -IPAddress ([string]$Cfg.ip) -PrefixLength ([int]$Cfg.prefix) | Out-Null
    }
    Set-NetIPInterface -InterfaceIndex $if -InterfaceMetric 5 -ErrorAction SilentlyContinue
    if (-not $Cfg.dc_ip) {
        Send-LabPhase "network: $($Cfg.ip)/$($Cfg.prefix) on the lab NIC (workgroup)"
        return
    }
    foreach ($n in @(Get-NetAdapter -ErrorAction SilentlyContinue)) {
        Set-DnsClientServerAddress -InterfaceIndex $n.ifIndex -ServerAddresses @([string]$Cfg.dc_ip)
        if ($n.ifIndex -ne $if) { Set-DnsClient -InterfaceIndex $n.ifIndex -RegisterThisConnectionsAddress $false -ErrorAction SilentlyContinue }
    }
    Send-LabPhase "network: $($Cfg.ip)/$($Cfg.prefix) on the lab NIC, DNS $($Cfg.dc_ip)"
}

# The local Administrator gets the lab's admin_password (the base image has the default one),
# and the next autologon uses it. On the DC this becomes the domain Administrator's password.
function Set-LabLocalAdmin($Cfg) {
    $pw = [string]$Cfg.admin_password
    if (-not $pw) { return }
    Invoke-LabNative 'net.exe' @('user', 'Administrator', $pw)
    Set-LabAutoLogon $env:COMPUTERNAME 'Administrator' $pw
}

# Run a native command only for its exit code (its output, stderr included, is dropped). The
# agent runs with ErrorActionPreference=Stop, under which a native command's stderr would throw.
function Test-LabNative([string]$Exe, [string[]]$Arguments) {
    $ErrorActionPreference = 'Continue'
    $null = & $Exe @Arguments 2>&1
    return ($LASTEXITCODE -eq 0)
}

# Workgroup mode: the lab's users as local accounts on this machine, in their (local) groups;
# a group that does not exist is created. Passwords never expire.
function New-LabLocalUsers($Cfg) {
    foreach ($u in @($Cfg.users)) {
        if (-not $u) { continue }
        $name = [string]$u.name
        $pw = [string]$u.password
        if (Test-LabNative 'net.exe' @('user', $name)) { Invoke-LabNative 'net.exe' @('user', $name, $pw) }
        else { Invoke-LabNative 'net.exe' @('user', $name, $pw, '/add') }
        if (-not (Test-LabNative 'net.exe' @('user', $name))) { throw "creating the local user $name failed (password too simple, or contains the user name?)" }
        try {
            $acct = [ADSI]"WinNT://./$name,user"
            $acct.UserFlags.Value = $acct.UserFlags.Value -bor 0x10000   # DONT_EXPIRE_PASSWD
            $acct.SetInfo()
        } catch { Send-LabPhase "user ${name}: could not set 'password never expires': $($_.Exception.Message)" }
        $groups = @($u.groups | Where-Object { $_ })
        foreach ($g in $groups) {
            if (-not (Test-LabNative 'net.exe' @('localgroup', $g))) { Invoke-LabNative 'net.exe' @('localgroup', $g, '/add') }
            [void](Test-LabNative 'net.exe' @('localgroup', $g, $name, '/add'))   # fails if already a member
            if (-not (Test-LabNative 'net.exe' @('localgroup', $g))) { throw "creating the local group $g failed" }
        }
        Send-LabPhase ("local user $name" + $(if ($groups.Count) { ' in ' + ($groups -join ', ') } else { '' }))
    }
}

# ---------------------------------------------------------------- roles / features / setup
#
# Baked into the 0 state during the build. A member installs these in the "configure" phase,
# logged on as the domain (or local) Administrator; the DC installs them inline after it has
# created the users (it is already the domain Administrator). ad-ds is the DC promotion itself
# and is skipped here. An unknown feature fails the build with the available list.

function Measure-LabList($List) {
    if ($List -eq $null) { return 0 }
    return @($List | Where-Object { $_ -ne $null }).Count
}

# True if this machine has build-time configuration (roles, features or setup scripts) to apply.
function Test-LabHasConfig($Cfg) {
    return ((Measure-LabList $Cfg.roles) -gt 0 -or (Measure-LabList $Cfg.features) -gt 0 -or (Measure-LabList $Cfg.setup) -gt 0)
}

function Install-LabFeatures($Cfg) {
    $feats = @($Cfg.features | Where-Object { $_ })
    if ($feats.Count -eq 0) { return }
    foreach ($f in $feats) {
        if (-not (Get-WindowsFeature -Name $f -ErrorAction SilentlyContinue)) {
            $avail = (Get-WindowsFeature | Where-Object { $_.Name } | ForEach-Object { [string]$_.Name }) -join ', '
            throw "feature '$f' is not available on this OS. Available features: $avail"
        }
    }
    Send-LabPhase ("installing features: " + ($feats -join ', '))
    $r = Install-WindowsFeature -Name $feats -IncludeManagementTools
    if (-not $r.Success) { throw ("Install-WindowsFeature (" + ($feats -join ', ') + ") failed, exit code " + $r.ExitCode) }
    foreach ($f in $feats) { Send-WtlEvent 'LAB_FEATURE' @('name', $f) }
}

function Install-LabRoles($Cfg) {
    foreach ($role in @($Cfg.roles | Where-Object { $_ })) {
        switch ([string]$role) {
            'ad-ds' { }   # the DC promotion already installed AD DS
            'ad-cs' { Install-LabAdCs $Cfg }
            'dhcp'  { Install-LabDhcp $Cfg }
            'iis'   { Install-LabIis $Cfg }
            default { throw "unknown role '$role'" }
        }
    }
}

# AD CS Enterprise Root CA (needs a domain; runs as a domain/enterprise admin). Idempotent: a
# second build run finds the CA already installed and only (re)publishes templates + the GPO.
# -Again: a CA reinstalled after its host was renamed (an environment's rename): a new key,
# database and AD objects under the same CA name.
function Install-LabAdCs($Cfg, [switch]$Again) {
    $o = $Cfg.ad_cs
    $caName = [string]$o.ca_name
    $keyLen = 2048; if ($o.key_length) { try { $keyLen = [int]$o.key_length } catch { } }
    $years = 5; if ($o.validity_years) { try { $years = [int]$o.validity_years } catch { } }
    Send-WtlEvent 'LAB_ROLE' @('name', 'ad-cs', 'state', 'installing', 'ca', $caName)
    $f = Install-WindowsFeature -Name ADCS-Cert-Authority -IncludeManagementTools
    if (-not $f.Success) { throw "Install-WindowsFeature ADCS-Cert-Authority failed, exit code $($f.ExitCode)" }
    Import-Module ADCSDeployment -ErrorAction SilentlyContinue
    $ca = @{ CAType = 'EnterpriseRootCA'; CACommonName = $caName; KeyLength = $keyLen; HashAlgorithmName = 'SHA256';
             ValidityPeriod = 'Years'; ValidityPeriodUnits = $years; Force = $true; ErrorAction = 'Stop' }
    if ($Again) { $ca['OverwriteExistingKey'] = $true; $ca['OverwriteExistingDatabase'] = $true; $ca['OverwriteExistingCAinDS'] = $true }
    try {
        Install-AdcsCertificationAuthority @ca
    } catch {
        $m = [string]$_.Exception.Message
        # 0x80070542 / "already installed": fine on a rebuild
        if ($m -notmatch 'already installed' -and $m -notmatch '0x80070542') { throw "Install-AdcsCertificationAuthority: $m" }
    }
    # wait for the CA service to answer
    for ($i = 0; $i -lt 30; $i++) {
        if (Test-LabNative 'certutil.exe' @('-ping')) { break }
        Start-Sleep -Seconds 2
    }
    if ($o.autoenroll) { Enable-LabAutoEnroll $Cfg }
    Send-WtlEvent 'LAB_ROLE' @('name', 'ad-cs', 'state', 'ready', 'ca', $caName)
}

# Publish the Workstation + User templates on the CA and link a domain GPO that turns on
# computer and user certificate auto-enrollment. The default template ACLs already grant
# Domain Computers / Domain Users Enroll + Autoenroll, so members pull certs on gpupdate.
$LabEnrollRight = [Guid]'0e10c968-78fb-11d2-90d4-00c04f79dc55'       # Certificate-Enrollment
$LabAutoEnrollRight = [Guid]'a05b8cc2-17bc-4802-a710-e7c15ab866a2'   # Certificate-AutoEnrollment

# Let GROUP (e.g. "Domain Users") read, enroll for and auto-enroll for the template at DN.
function Grant-LabTemplateEnroll([string]$Dn, [string]$Netbios, [string]$Group) {
    $sid = (New-Object System.Security.Principal.NTAccount("$Netbios\$Group")).Translate([System.Security.Principal.SecurityIdentifier])
    $t = New-Object System.DirectoryServices.DirectoryEntry("LDAP://$Dn")
    $sec = $t.ObjectSecurity
    $sec.AddAccessRule((New-Object System.DirectoryServices.ActiveDirectoryAccessRule($sid, 'GenericRead', 'Allow')))
    foreach ($g in @($LabEnrollRight, $LabAutoEnrollRight)) {
        $sec.AddAccessRule((New-Object System.DirectoryServices.ActiveDirectoryAccessRule($sid, 'ExtendedRight', 'Allow', $g)))
    }
    $t.ObjectSecurity = $sec
    $t.CommitChanges()
}

# The built-in User template is version 1, which Windows never auto-enrolls, and it requires an
# e-mail address. Make a version 2 copy, "WTLUser" (subject from the directory path, UPN in the
# SAN, auto-enrollment on), with its own template OID. ADSI only: no AD module on a member.
function New-LabUserTemplate([string]$Netbios) {
    $cfgNc = [string]([ADSI]'LDAP://RootDSE').configurationNamingContext
    $pks = "CN=Public Key Services,CN=Services,$cfgNc"
    $dn = "CN=WTLUser,CN=Certificate Templates,$pks"
    if ([System.DirectoryServices.DirectoryEntry]::Exists("LDAP://$dn")) { return }
    $src = New-Object System.DirectoryServices.DirectoryEntry("LDAP://CN=User,CN=Certificate Templates,$pks")
    $oidRoot = [ADSI]"LDAP://CN=OID,$pks"
    $rnd = New-Object System.Random
    $oid = [string]$oidRoot.psbase.Properties['msPKI-Cert-Template-OID'].Value + '.' + $rnd.Next(1000000, 99999999) + '.' + $rnd.Next(1000000, 99999999)
    # the template's OID object, as the Certificate Templates console creates it
    $o = $oidRoot.Create('msPKI-Enterprise-Oid', 'CN=' + $rnd.Next(1000000, 99999999) + '.' + ([Guid]::NewGuid().ToString('N').ToUpper()))
    $o.Put('flags', 1)
    $o.Put('displayName', 'WTL User')
    $o.Put('msPKI-Cert-Template-OID', $oid)
    $o.SetInfo()
    $c = ([ADSI]"LDAP://CN=Certificate Templates,$pks").Create('pKICertificateTemplate', 'CN=WTLUser')
    foreach ($a in @('pKIDefaultKeySpec', 'pKIKeyUsage', 'pKIMaxIssuingDepth', 'pKICriticalExtensions', 'pKIExpirationPeriod',
                     'pKIOverlapPeriod', 'pKIExtendedKeyUsage', 'pKIDefaultCSPs', 'msPKI-RA-Signature', 'msPKI-Private-Key-Flag')) {
        $v = $src.Properties[$a].Value
        if ($v -ne $null) { $c.Put($a, $v) }
    }
    $c.Put('displayName', 'WTL User')
    $c.Put('revision', 100)
    # not IS_DEFAULT (0x10000) any more, IS_MODIFIED (0x20000), AUTO_ENROLLMENT (0x20)
    $c.Put('flags', (([int]$src.Properties['flags'].Value -band (-bnot 0x10000)) -bor 0x20000 -bor 0x20))
    $c.Put('msPKI-Template-Schema-Version', 2)
    $c.Put('msPKI-Template-Minor-Revision', 1)
    $c.Put('msPKI-Cert-Template-OID', $oid)
    $c.Put('msPKI-Minimal-Key-Size', 2048)
    $c.Put('msPKI-Enrollment-Flag', 0x29)                    # symmetric algs, publish to DS, auto-enroll
    $c.Put('msPKI-Certificate-Name-Flag', -2113929216)      # 0x82000000: SAN UPN + subject = DN
    $c.Put('msPKI-Certificate-Application-Policy', $src.Properties['pKIExtendedKeyUsage'].Value)
    $c.SetInfo()
    Grant-LabTemplateEnroll $dn $Netbios 'Domain Users'
    Send-LabPhase 'certificate template WTLUser (v2 copy of User, auto-enroll) created'
}

function Enable-LabAutoEnroll($Cfg) {
    $netbios = [string]$Cfg.netbios
    $pks = 'CN=Public Key Services,CN=Services,' + [string]([ADSI]'LDAP://RootDSE').configurationNamingContext
    New-LabUserTemplate $netbios
    # Workstation Authentication (v2) for computers: make sure Domain Computers may auto-enroll
    Grant-LabTemplateEnroll "CN=Workstation,CN=Certificate Templates,$pks" $netbios 'Domain Computers'
    # Publishing a template = adding its name to the CA's enrollment-service object in AD
    # (what Add-CATemplate / certutil -SetCATemplates do too). Written with ADSI, so a freshly
    # created template the CA's cache has not seen yet is no obstacle; certsvc reloads it below.
    $ca = [string]$Cfg.ad_cs.ca_name
    $es = New-Object System.DirectoryServices.DirectoryEntry("LDAP://CN=$ca,CN=Enrollment Services,$pks")
    $last = ''
    for ($i = 1; $i -le 12; $i++) {
        try {
            $have = @($es.Properties['certificateTemplates'] | ForEach-Object { [string]$_ })
            foreach ($t in @('Workstation', 'WTLUser')) {
                if ($have -notcontains $t) { [void]$es.Properties['certificateTemplates'].Add($t) }
            }
            $es.CommitChanges()
            $es.RefreshCache()
            $now = @($es.Properties['certificateTemplates'] | ForEach-Object { [string]$_ })
            if (($now -contains 'Workstation') -and ($now -contains 'WTLUser')) { $last = ''; break }
            $last = 'the templates are not in certificateTemplates after the write: ' + ($now -join ', ')
        } catch { $last = $_.Exception.Message }
        Send-LabPhase "publishing templates on $ca, attempt ${i}: $last"
        Start-Sleep -Seconds 10
    }
    if ($last) { throw "publishing the certificate templates Workstation + WTLUser on $ca failed: $last" }
    # the CA reads its template list at start
    Restart-Service certsvc -Force
    for ($i = 0; $i -lt 30; $i++) {
        if (Test-LabNative 'certutil.exe' @('-ping')) { break }
        Start-Sleep -Seconds 2
    }
    # the GPO cmdlets come from GPMC; add it if the CA machine does not have it yet
    if (-not (Get-Module -ListAvailable -Name GroupPolicy)) {
        $g = Install-WindowsFeature -Name GPMC
        if (-not $g.Success) { throw "Install-WindowsFeature GPMC failed, exit code $($g.ExitCode) (needed for the auto-enrollment GPO)" }
    }
    Import-Module GroupPolicy -ErrorAction SilentlyContinue
    $gpoName = 'WTL Certificate Auto-Enrollment'
    $gpo = Get-GPO -Name $gpoName -ErrorAction SilentlyContinue
    if (-not $gpo) { $gpo = New-GPO -Name $gpoName }
    # AEPolicy 7 = enabled + renew expiring + update templates (computer and user)
    Set-GPRegistryValue -Name $gpoName -Key 'HKLM\Software\Policies\Microsoft\Cryptography\AutoEnrollment' -ValueName 'AEPolicy' -Type DWord -Value 7 | Out-Null
    Set-GPRegistryValue -Name $gpoName -Key 'HKCU\Software\Policies\Microsoft\Cryptography\AutoEnrollment' -ValueName 'AEPolicy' -Type DWord -Value 7 | Out-Null
    # the domain's DN from RootDSE (a member has no ActiveDirectory module)
    $domainDn = [string]([ADSI]'LDAP://RootDSE').defaultNamingContext
    try { New-GPLink -Name $gpoName -Target $domainDn -LinkEnabled Yes -ErrorAction Stop | Out-Null } catch {
        if ("$($_.Exception.Message)" -notmatch 'already linked') { throw "linking the auto-enrollment GPO to ${domainDn}: $($_.Exception.Message)" }
    }
    Send-LabPhase "auto-enrollment GPO linked to $domainDn; templates Workstation + WTLUser published"
}

# DHCP server: a scope for the lab subnet, router + DNS = the DC, authorized in AD when there
# is a domain.
function Install-LabDhcp($Cfg) {
    $d = $Cfg.dhcp
    $start = [string]$d.start; $end = [string]$d.end; $mask = [string]$d.mask; $router = [string]$d.router
    Send-WtlEvent 'LAB_ROLE' @('name', 'dhcp', 'state', 'installing', 'scope', "$start-$end")
    $f = Install-WindowsFeature -Name DHCP -IncludeManagementTools
    if (-not $f.Success) { throw "Install-WindowsFeature DHCP failed, exit code $($f.ExitCode)" }
    Import-Module DhcpServer -ErrorAction SilentlyContinue
    $have = Get-DhcpServerv4Scope -ErrorAction SilentlyContinue | Where-Object { [string]$_.StartRange -eq $start }
    if (-not $have) {
        Add-DhcpServerv4Scope -Name 'LabScope' -StartRange $start -EndRange $end -SubnetMask $mask -State Active -ErrorAction Stop
    }
    $scope = Get-DhcpServerv4Scope -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($scope -and $router) {
        try { Set-DhcpServerv4OptionValue -ScopeId $scope.ScopeId -Router $router -DnsServer $router -ErrorAction Stop } catch { Send-LabPhase "DHCP options: $($_.Exception.Message)" }
    }
    if ([string]$Cfg.mode -ne 'workgroup') {
        try { Add-DhcpServerInDC -DnsName ("$env:COMPUTERNAME." + [string]$Cfg.domain) -IPAddress ([string]$Cfg.ip) -ErrorAction Stop } catch {
            if ("$($_.Exception.Message)" -notmatch 'already') { Send-LabPhase "DHCP authorize: $($_.Exception.Message)" }
        }
    }
    # tell Server Manager the post-install config is done (no yellow bang on screenshots)
    try {
        $sm = 'HKLM:\SOFTWARE\Microsoft\ServerManager\Roles\12'
        if (Test-Path $sm) { Set-ItemProperty -Path $sm -Name 'ConfigurationState' -Value 2 -ErrorAction SilentlyContinue }
    } catch { }
    Send-WtlEvent 'LAB_ROLE' @('name', 'dhcp', 'state', 'ready', 'scope', "$start-$end")
}

# IIS: Web-Server + the management console (+ ASP.NET 4.5 where available), the default site
# serving a test page at http://<machine>/.
# The IIS test page: names this computer, so a renamed machine writes it again.
function Write-LabIisPage([string]$Path) {
    $html = "<html><head><title>win-test-lab</title></head><body><h1>win-test-lab</h1><p>IIS on $env:COMPUTERNAME is up.</p></body></html>"
    [System.IO.File]::WriteAllText((Join-Path $Path 'index.html'), $html)
}

function Install-LabIis($Cfg) {
    $o = $Cfg.iis
    Send-WtlEvent 'LAB_ROLE' @('name', 'iis', 'state', 'installing')
    $feats = @('Web-Server', 'Web-Mgmt-Console', 'Web-Default-Doc')
    if (Get-WindowsFeature -Name Web-Asp-Net45 -ErrorAction SilentlyContinue) { $feats += 'Web-Asp-Net45' }
    $r = Install-WindowsFeature -Name $feats -IncludeManagementTools
    if (-not $r.Success) { throw "Install-WindowsFeature (IIS) failed, exit code $($r.ExitCode)" }
    $path = [string]$o.site_path
    if (-not $path) { $path = 'C:\inetpub\wwwroot' }
    if (-not (Test-Path -LiteralPath $path)) { New-Item -ItemType Directory -Path $path -Force | Out-Null }
    if (-not (Test-Path -LiteralPath (Join-Path $path 'index.html'))) { Write-LabIisPage $path }
    try { iisreset.exe /start | Out-Null } catch { }
    Send-WtlEvent 'LAB_ROLE' @('name', 'iis', 'state', 'ready', 'path', $path)
}

# Run the build-time setup scripts, in order, through the SYSTEM worker (so "system" has full
# rights and an "as" user runs with its own token). A non-zero exit fails the build.
function Invoke-LabSetup($Cfg, [string]$LabDir) {
    $items = @($Cfg.setup | Where-Object { $_ })
    if ($items.Count -eq 0) { return }
    $runDir = 'C:\WTL\setup'
    if (-not (Test-Path $runDir)) { New-Item -ItemType Directory -Path $runDir -Force | Out-Null }
    $n = 0
    foreach ($s in $items) {
        $n++
        $path = Join-Path $LabDir (([string]$s.file).Replace('/', '\'))
        if (-not (Test-Path -LiteralPath $path)) { throw "setup script not found on the control disc: $($s.file)" }
        $as = [string]$s.as_
        if (-not $as) { $as = 'system' }
        $out = Join-Path $runDir ("setup$n.out"); $err = Join-Path $runDir ("setup$n.err")
        $req = @{ action = 'run'; path = $path; cwd = $LabDir; timeout = 600; out = $out; err = $err; args = [string]$s.args }
        if ($as -eq 'user') {
            $req['user'] = [string]$s.user
            $req['password'] = [string]$s.password
            $req['domain'] = [string]$Cfg.netbios
            if ([string]$Cfg.mode -eq 'workgroup') { $req['domain'] = '.' }
        }
        Send-WtlEvent 'LAB_SETUP' @('n', $n, 'as', $as, 'script', ([string]$s.file), 'state', 'running')
        $res = Invoke-SvcRequest $req 660
        $tail = ''
        try { if (Test-Path $err) { $tail = (Get-Content -LiteralPath $err -ErrorAction SilentlyContinue | Select-Object -Last 5) -join '; ' } } catch { }
        if (-not $res.ok) { throw "setup script $($s.file) could not start: $($res.error)" }
        if ($res.timed_out) { throw "setup script $($s.file) timed out" }
        if ([int]$res.exit -ne 0) { throw "setup script $($s.file) failed with exit $($res.exit). $tail" }
        Send-WtlEvent 'LAB_SETUP' @('n', $n, 'as', $as, 'script', ([string]$s.file), 'state', 'ok')
    }
}

# Apply this machine's build-time configuration: roles, then features, then setup scripts.
function Invoke-LabConfigure($Cfg, [string]$LabDir) {
    Install-LabRoles $Cfg
    Install-LabFeatures $Cfg
    Invoke-LabSetup $Cfg $LabDir
}

# ---------------------------------------------------------------- domain controller

function New-LabUser($Cfg, $U) {
    $name = [string]$U.name
    $pw = ConvertTo-LabSecure ([string]$U.password)
    $exists = Get-ADUser -Filter "SamAccountName -eq '$name'" -ErrorAction SilentlyContinue
    if (-not $exists) {
        New-ADUser -Name $name -SamAccountName $name -UserPrincipalName "$name@$($Cfg.domain)" `
            -AccountPassword $pw -Enabled $true -PasswordNeverExpires $true -ChangePasswordAtLogon $false
    } else {
        # left over from an earlier run (e.g. created disabled when its password was rejected)
        Set-ADAccountPassword -Identity $name -Reset -NewPassword $pw
        Set-ADUser -Identity $name -PasswordNeverExpires $true -ChangePasswordAtLogon $false
        Enable-ADAccount -Identity $name
    }
    $groups = @($U.groups | Where-Object { $_ })
    foreach ($g in $groups) {
        # a group named in the lab but not in AD yet is created (a global security group under Users)
        $have = Get-ADGroup -Filter "Name -eq '$g'" -ErrorAction SilentlyContinue
        if (-not $have) { New-ADGroup -Name $g -GroupScope Global -GroupCategory Security }
        # already a member (e.g. "Domain Users", every user's primary group): nothing to do
        try { Add-ADGroupMember -Identity $g -Members $name -ErrorAction Stop } catch {
            if ("$($_.Exception.Message)" -notmatch 'already a member') { throw }
        }
    }
    Send-LabPhase ("user $($Cfg.netbios)\$name" + $(if ($groups.Count) { ' in ' + ($groups -join ', ') } else { '' }))
}

function Invoke-LabDc($Cfg, [string]$LabDir) {
    $phase = Get-LabPhase
    if ($phase -eq 'new') {
        # the machine key is the Windows computer name. Rename before promoting (a promoted DC
        # cannot be renamed), then reboot and re-enter 'new' with the name matching. The local
        # Administrator gets admin_password first: promotion makes it the domain Administrator.
        Set-LabLocalAdmin $Cfg
        if (Rename-LabComputer $Cfg) { return 'reboot' }
        Set-LabNetwork $Cfg
        Set-LabShutdownFriendly
        Send-LabPhase 'installing the AD DS role'
        $f = Install-WindowsFeature -Name AD-Domain-Services -IncludeManagementTools
        if (-not $f.Success) { throw "Install-WindowsFeature AD-Domain-Services failed (exit code $($f.ExitCode))" }
        Import-Module ADDSDeployment
        Send-LabPhase "creating forest $($Cfg.domain) (NetBIOS $($Cfg.netbios)), a few minutes"
        $r = Install-ADDSForest -DomainName ([string]$Cfg.domain) -DomainNetbiosName ([string]$Cfg.netbios) -InstallDns `
            -SafeModeAdministratorPassword (ConvertTo-LabSecure ([string]$Cfg.admin_password)) `
            -NoRebootOnCompletion -Force -WarningAction SilentlyContinue
        if ($r -ne $null -and $r.Status -ne $null -and [string]$r.Status -ne 'Success') {
            throw "Install-ADDSForest: $($r.Status) $($r.Message)"
        }
        # the local Administrator is now the domain's Administrator (same password)
        Set-LabAutoLogon ([string]$Cfg.netbios) 'Administrator' ([string]$Cfg.admin_password)
        Set-LabPhase 'promoted'
        Send-WtlEvent 'LAB_REBOOT' @('phase', 'promoted')
        Restart-Computer -Force
        return 'reboot'
    }

    # right after boot AD Web Services is not up yet: no AD: drive, and retry until it answers
    $env:ADPS_LoadDefaultDrive = 0
    $deadline = (Get-Date).AddMinutes(15)
    $d = $null
    while ($d -eq $null) {
        try {
            Import-Module ActiveDirectory -ErrorAction Stop
            $d = Get-ADDomain -ErrorAction Stop
        } catch {
            if ((Get-Date) -ge $deadline) { throw "Active Directory is not answering: $($_.Exception.Message)" }
            Start-Sleep -Seconds 10
        }
    }
    if ($phase -eq 'promoted') {
        foreach ($u in @($Cfg.users)) { New-LabUser $Cfg $u }
        # the DC is already the domain Administrator: install its own roles/features/setup now
        # (dc machines never carry a run during the build, so this is build-time only)
        if (Test-LabHasConfig $Cfg) {
            Register-LabSvc $LabDir
            Send-WtlEvent 'LAB_CONFIGURE' @('machine', $env:COMPUTERNAME, 'role', 'dc')
            Invoke-LabConfigure $Cfg $LabDir
        }
        Set-LabPhase 'ready'
    }
    Send-WtlEvent 'LAB_DC_READY' @('domain', $d.DNSRoot, 'netbios', $d.NetBIOSName, 'dc', $env:COMPUTERNAME, 'ip', $Cfg.ip)
    Send-LabLicense
    return 'ready'
}

# An evaluation edition's time left: WTL LAB_LICENSE machine=.. minutes=N (the host keeps it
# in <vm>.license.json; `wtl start` warns when it runs low). Sent after the ready event, and
# the query gets 20 s: the licensing service can be slow (or stuck), and the lab must not
# wait for it. Best-effort, silent; nothing for a licensed (non-evaluation) Windows.
function Send-LabLicense {
    try {
        $win = '55c92734-d682-4d71-983e-d6ec3f16059f'   # the Windows application ID
        $p = @(Get-CimInstance -ClassName SoftwareLicensingProduct -Filter "ApplicationID='$win' AND PartialProductKey IS NOT NULL" -OperationTimeoutSec 20 -ErrorAction Stop) | Select-Object -First 1
        if ($p -and [string]$p.Description -match 'EVAL') {
            Send-WtlEvent 'LAB_LICENSE' @('machine', $env:COMPUTERNAME, 'minutes', [int]$p.GracePeriodRemaining)
        }
    } catch { }
}

# ---------------------------------------------------------------- client

function Wait-LabDc($Cfg) {
    $srv = "_ldap._tcp.dc._msdcs.$($Cfg.domain)"
    $deadline = (Get-Date).AddMinutes(60)
    $n = 0
    while ($true) {
        try {
            $r = Resolve-DnsName -Name $srv -Type SRV -Server ([string]$Cfg.dc_ip) -DnsOnly -QuickTimeout -ErrorAction Stop
            if ($r) { return }
        } catch { }
        if ((Get-Date) -ge $deadline) { throw "the DC $($Cfg.dc_ip) did not answer $srv within 60 min" }
        if ($n % 10 -eq 0) { Send-LabPhase "waiting for the domain controller $($Cfg.dc_ip)" }
        $n++
        Start-Sleep -Seconds 6
    }
}

# A member booted together with its DC may have asked for its secure channel before the DC
# answered; Windows Server 2019 then keeps ERROR_NO_LOGON_SERVERS until Netlogon retries, minutes
# later, and anything that asks the domain meanwhile is told "the trust relationship failed".
# The SYSTEM worker verifies it and resets it (the logged-on user may not); a worker from an older
# 0 state does not know the request, and the member goes on as before.
function Wait-LabSecureChannel($Cfg) {
    $domain = [string]$Cfg.domain
    try { $res = Invoke-SvcRequest @{ action = 'secure-channel'; domain = $domain } 180 } catch {
        Send-LabPhase "the secure channel to $domain was not checked: $($_.Exception.Message)"
        return
    }
    if (-not $res.ok) { Send-LabPhase "the secure channel to ${domain}: $($res.error)"; return }
    if ([int]$res.resets -gt 0) { Send-LabPhase "the secure channel to $domain came up after $($res.resets) reset(s)" }
}

# Register the SYSTEM worker (labsvc.ps1) to run at every boot. Done while we are still
# Administrator (the join phase); the limited LAB\student later talks to it via C:\WTL\svc.
# labsvc.ps1 and agent.ps1 ship on the lab CD next to lab.ps1: copy them to the fixed baked
# paths first (the base image's agent may be older than this lab's).
function Register-LabSvc([string]$LabDir) {
    foreach ($f in 'labsvc.ps1', 'agent.ps1') {
        $src = Join-Path $LabDir $f
        if (-not (Test-Path -LiteralPath $src)) { continue }
        $dst = Join-Path 'C:\WTL' $f
        Copy-Item -LiteralPath $src -Destination $dst -Force
        # files from a CD keep ReadOnly, which would block the next update
        try { (Get-Item -LiteralPath $dst).IsReadOnly = $false } catch { }
    }
    $cmd = 'powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File C:\WTL\labsvc.ps1'
    Invoke-LabNative 'schtasks.exe' @('/Create', '/TN', 'WTL-Svc', '/TR', $cmd, '/SC', 'ONSTART',
        '/RU', 'SYSTEM', '/RL', 'HIGHEST', '/F')
    Invoke-LabNative 'schtasks.exe' @('/Run', '/TN', 'WTL-Svc')
}

function Invoke-LabClient($Cfg, [string]$LabDir) {
    $phase = Get-LabPhase
    $ad = ([string]$Cfg.mode -ne 'workgroup')
    # the account this machine logs on as: its logon user, else Administrator; in the domain
    # (AD) or on this machine (workgroup)
    $user = [string]$Cfg.logon_user
    $pass = [string]$Cfg.logon_password
    if (-not $user) { $user = 'Administrator'; $pass = [string]$Cfg.admin_password }
    $realm = [string]$Cfg.netbios
    if (-not $ad) { $realm = Get-LabHostname $Cfg }
    if ($phase -eq 'new') {
        Set-LabNetwork $Cfg
        Set-LabShutdownFriendly
        # the agent runs as the logon user from now on: it writes its log and output under C:\WTL
        Invoke-LabNative 'icacls.exe' @('C:\WTL', '/grant', '*S-1-5-32-545:(OI)(CI)M', '/T', '/Q')
        Register-LabSvc $LabDir
        # programs are unpacked on the user's desktop; Defender (2016+) must not eat them
        if (Get-Command Add-MpPreference -ErrorAction SilentlyContinue) {
            try { Add-MpPreference -ExclusionPath 'C:\Users' -ErrorAction Stop } catch { Send-LabPhase "Defender exclusion failed: $($_.Exception.Message)" }
        }
        Set-LabLocalAdmin $Cfg
        if (-not $ad) {
            # workgroup: local users + groups, rename to the computer name; one reboot
            New-LabLocalUsers $Cfg
            $want = Get-LabHostname $Cfg
            if ($want -and $env:COMPUTERNAME -ne $want) {
                Send-LabPhase "renaming this computer $env:COMPUTERNAME -> $want"
                Rename-Computer -NewName $want -Force -ErrorAction Stop -WarningAction SilentlyContinue
            }
            # a machine with build config stays Administrator for the configure phase, then
            # switches to its final logon user; otherwise it logs straight on as that user
            if (Test-LabHasConfig $Cfg) {
                Set-LabAutoLogon $realm 'Administrator' ([string]$Cfg.admin_password)
                Set-LabPhase 'configure'
            } else {
                Set-LabAutoLogon $realm $user $pass
                Set-LabPhase 'joined'
            }
            Send-WtlEvent 'LAB_JOINED' @('workgroup', $want, 'autologon', "$realm\$user")
            Restart-Computer -Force
            return 'reboot'
        }
        Wait-LabDc $Cfg
        $cred = New-Object System.Management.Automation.PSCredential(([string]$Cfg.netbios + '\Administrator'), (ConvertTo-LabSecure ([string]$Cfg.admin_password)))
        # multi-machine lab: rename to the machine key as we join (one reboot does both) so the
        # Windows computer name matches the lab's machine name.
        $join = @{ DomainName = [string]$Cfg.domain; Credential = $cred; Force = $true; ErrorAction = 'Stop'; WarningAction = 'SilentlyContinue' }
        $want = Get-LabHostname $Cfg
        if ($want -and $env:COMPUTERNAME -ne $want) { $join['NewName'] = $want }
        # DNS answers before the new DC finishes its first boot ("Applying computer settings" takes
        # 5-10 min on 2016/2019): keep trying for 20 min
        for ($i = 1; ; $i++) {
            try {
                Add-Computer @join
                break
            } catch {
                # an attempt can join and still report an error (a timeout after the DC answered):
                # then every retry says "already in that domain". Joined is joined; finish the rename.
                $now = Get-WmiObject -Class Win32_ComputerSystem
                if ($now.PartOfDomain -and ([string]$now.Domain -eq [string]$Cfg.domain)) {
                    Send-LabPhase "joined $($Cfg.domain) (an earlier attempt succeeded: $($_.Exception.Message))"
                    $pending = [string](Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\ComputerName\ComputerName').ComputerName
                    if ($want -and $pending -ne $want) {
                        Rename-Computer -NewName $want -DomainCredential $cred -Force -ErrorAction Stop -WarningAction SilentlyContinue
                    }
                    break
                }
                if ($i -ge 40) { throw "joining $($Cfg.domain) failed: $($_.Exception.Message)" }
                if ($i % 4 -eq 1) { Send-LabPhase "join attempt $i failed (DC still starting?): $($_.Exception.Message)" }
                Start-Sleep -Seconds 30
            }
        }
        # a machine with build config stays the domain Administrator for the configure phase
        # (roles like ad-cs/dhcp need that token), then switches to its final logon user
        if (Test-LabHasConfig $Cfg) {
            Set-LabAutoLogon ([string]$Cfg.netbios) 'Administrator' ([string]$Cfg.admin_password)
        } else {
            Set-LabAutoLogon $realm $user $pass
        }
        # the first domain logon has no cached credentials: wait for the network before logging on
        $pol = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows NT\CurrentVersion\Winlogon'
        if (-not (Test-Path $pol)) { New-Item -Path $pol -Force | Out-Null }
        New-ItemProperty -Path $pol -Name 'SyncForegroundPolicy' -Value 1 -PropertyType DWord -Force | Out-Null
        if (Test-LabHasConfig $Cfg) { Set-LabPhase 'configure' } else { Set-LabPhase 'joined' }
        Send-WtlEvent 'LAB_JOINED' @('domain', $Cfg.domain, 'autologon', "$realm\$user")
        Restart-Computer -Force
        return 'reboot'
    }

    # phase 'configure' (build only): logged on as the Administrator, apply roles/features/setup,
    # then switch autologon to the final logon user and reboot into 'joined'
    if ($phase -eq 'configure') {
        if ($ad) { Wait-LabDc $Cfg }
        Send-WtlEvent 'LAB_CONFIGURE' @('machine', $env:COMPUTERNAME, 'role', 'member')
        Invoke-LabConfigure $Cfg $LabDir
        Set-LabAutoLogon $realm $user $pass
        Set-LabPhase 'joined'
        Send-WtlEvent 'LAB_CONFIGURED' @('machine', $env:COMPUTERNAME, 'autologon', "$realm\$user")
        Restart-Computer -Force
        return 'reboot'
    }

    $who = "$env:USERDOMAIN\$env:USERNAME"
    $cs = Get-WmiObject -Class Win32_ComputerSystem
    if ($env:USERDOMAIN -ne $realm -or $env:USERNAME -ne $user) {
        throw "logged on as $who, expected $realm\$user (autologon)"
    }
    if (-not $ad) {
        Send-WtlEvent 'LAB_CLIENT_READY' @('user', $who, 'workgroup', $cs.Workgroup, 'computer', $env:COMPUTERNAME, 'ip', $Cfg.ip)
        Send-LabLicense
        return 'ready'
    }
    # boots from the 0 state start DC and client together: the program should find the domain up
    Wait-LabDc $Cfg
    if (-not $cs.PartOfDomain) { throw 'this computer is not in a domain' }
    Wait-LabSecureChannel $Cfg
    $dc = ''
    try { $dc = [System.DirectoryServices.ActiveDirectory.Domain]::GetCurrentDomain().FindDomainController().Name } catch {
        Send-LabPhase "DC lookup failed: $($_.Exception.Message)"
    }
    Send-WtlEvent 'LAB_CLIENT_READY' @('user', $who, 'domain', $cs.Domain, 'computer', $env:COMPUTERNAME, 'dc', $dc, 'ip', $Cfg.ip)
    Send-LabLicense
    return 'ready'
}

# ---------------------------------------------------------------- mounts + run steps
# ---- talk to the SYSTEM worker (labsvc.ps1) through C:\WTL\svc ----------------
# The queue of the worker that serves this script (see Use-LabWorker)
$script:SvcDir = 'C:\WTL\svc'
# The control disc's folder, set by Invoke-Lab
$script:LabDir = ''
# Is the worker the labsvc.ps1 this lab.ps1 came with? $null until Use-LabWorker looked.
$script:SvcOwn = $null

# lab.json "slow": how many times longer every fixed wait here is (>1 when the host emulates this
# machine's CPU; PowerShell alone then takes ~50 s to start). Set by Invoke-Lab.
$script:LabSlow = 1

# The worker is a boot task (WTL-Svc), and Windows starts boot tasks when it gets to them:
# Windows 11 has started it 2 minutes after the user's logon. Until the worker has answered once
# in this boot, a request may wait this long for it to start; after that, the normal timeout.
$SvcStartS = 900
$script:SvcAnswered = $false

# How long an answer may take to be whole once its file is there (see Read-SvcResult).
$SvcReadS = 5

# Written under another name and renamed: the worker takes what it finds as *.req.json at once.
# Hidden until then, as the worker lists no hidden file: Windows still refuses to open a file
# while its rename ends.
function Write-SvcRequest([string]$ReqPath, $Req) {
    $tmp = $ReqPath + '.tmp'
    [System.IO.File]::WriteAllText($tmp, ($Req | ConvertTo-Json -Compress))
    [System.IO.File]::SetAttributes($tmp, 'Hidden')
    [System.IO.File]::Move($tmp, $ReqPath)
    [System.IO.File]::SetAttributes($ReqPath, 'Normal')
}

# The worker's answer, its file deleted. The worker of a lab built by wtl 0.9.0 or older writes it
# in place, so it may still be open or half there: read again until it is whole.
function Read-SvcResult([string]$ResPath) {
    $until = [DateTime]::Now.AddSeconds($SvcReadS * $script:LabSlow)
    while ($true) {
        try {
            $res = [System.IO.File]::ReadAllText($ResPath) | ConvertFrom-Json
            if ($res -eq $null) { throw 'it is empty' }
            break
        } catch {
            if ([DateTime]::Now -ge $until) { throw "the privileged worker's answer could not be read: $($_.Exception.Message)" }
        }
        Start-Sleep -Milliseconds 100
    }
    try { Remove-Item -LiteralPath $ResPath -Force } catch { }
    return $res
}

function Invoke-SvcRequest($Req, [int]$TimeoutS = 120) {
    $TimeoutS = $TimeoutS * $script:LabSlow
    if (-not $script:SvcAnswered) { $TimeoutS = [Math]::Max($TimeoutS, $SvcStartS * $script:LabSlow) }
    if (-not (Test-Path $script:SvcDir)) { New-Item -ItemType Directory -Path $script:SvcDir -Force | Out-Null }
    $id = [Guid]::NewGuid().ToString('N')
    $reqPath = Join-Path $script:SvcDir ($id + '.req.json')
    $resPath = Join-Path $script:SvcDir ($id + '.res.json')
    Write-SvcRequest $reqPath $Req
    $start = [DateTime]::Now
    $deadline = $start.AddSeconds($TimeoutS)
    $told = $false
    while (-not (Test-Path -LiteralPath $resPath)) {
        if ([DateTime]::Now -ge $deadline) { throw "the privileged worker did not answer within ${TimeoutS}s (is WTL-Svc running?)" }
        if (-not $script:SvcAnswered -and -not $told -and ([DateTime]::Now - $start).TotalSeconds -ge 30) {
            Send-LabPhase 'waiting for the SYSTEM worker (WTL-Svc) to start'
            $told = $true
        }
        Start-Sleep -Milliseconds 300
    }
    $res = Read-SvcResult $resPath
    if (-not $script:SvcAnswered -and $told) {
        Send-LabPhase ('the SYSTEM worker answered after {0:N0}s' -f ([DateTime]::Now - $start).TotalSeconds)
    }
    $script:SvcAnswered = $true
    return $res
}

# The worker a lab was built with is as old as the lab: one from wtl 0.11.0 or older runs one
# program at a time, and none after one that was left running. Where the baked worker is not the
# labsvc.ps1 on this control disc, it starts that one, once a boot, which then serves this script
# on a queue of its own. If that fails, the baked one serves on.
function Use-LabWorker {
    if ($script:SvcOwn -ne $null) { return }
    $script:SvcOwn = $false
    $baked = $script:SvcDir
    try {
        $own = [System.IO.File]::ReadAllText((Join-Path $script:LabDir 'labsvc.ps1'))
        # it answers once it is up, and by then has written which labsvc.ps1 it is (0.12.0 on)
        [void](Invoke-SvcRequest @{ action = 'hello' })
        $mark = Join-Path $baked 'worker.ps1'
        if ((Test-Path -LiteralPath $mark) -and [System.IO.File]::ReadAllText($mark) -ceq $own) { $script:SvcOwn = $true; return }
        $runDir = 'C:\WTL\run'
        if (-not (Test-Path $runDir)) { New-Item -ItemType Directory -Path $runDir -Force | Out-Null }
        $file = Join-Path $runDir 'labsvc.ps1'
        [System.IO.File]::WriteAllText($file, $own)
        $queue = 'C:\WTL\svc2'
        $res = Invoke-SvcRequest @{ action = 'run'; path = (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe');
            args = "-NoProfile -ExecutionPolicy Bypass -File `"$file`" -Queue `"$queue`" -Detach"; cwd = $runDir; timeout = 60 * $script:LabSlow;
            out = (Join-Path $runDir 'labsvc.out'); err = (Join-Path $runDir 'labsvc.err'); env = @{} }
        if (-not $res.ok -or $res.exit -ne 0) { throw "starting it ended with exit $($res.exit) $($res.error)" }
        $script:SvcDir = $queue
        [void](Invoke-SvcRequest @{ action = 'hello' })
        $script:SvcOwn = $true
    } catch {
        $script:SvcDir = $baked
        Send-LabPhase ("the lab's own worker stays, one program at a time: " + $_.Exception.Message)
    }
}

# Assign each mounted disc its fixed drive letter (needs privilege -> the SYSTEM worker). A
# wtl disc in the way moves to a letter none of these mounts wants.
function Set-LabMounts($Mounts) {
    if (@($Mounts | Where-Object { $_ }).Count) { Use-LabWorker }
    $reserved = ''
    foreach ($m in @($Mounts)) { if ($m) { $reserved += ([string]$m.letter).ToUpper() } }
    foreach ($m in @($Mounts)) {
        $letter = ([string]$m.letter).ToUpper()
        $res = Invoke-SvcRequest @{ action = 'mount'; letter = $letter; reserved = $reserved }
        if (-not $res.ok) { throw "mount ${letter}: failed: $($res.error)" }
        Send-WtlEvent 'LAB_MOUNT' @('letter', $res.letter, 'host', [string]$m.host)
    }
}

# ---------------------------------------------------------------- run steps
#
# An AD lab is one DC + N domain-joined members; a workgroup lab is standalone machines with
# local users. Every machine runs the steps the host put on its control disc (the DC too). A
# step's `as` is "system" (the SYSTEM worker), "logon" (this machine's own logged-on user,
# foreground), or "user" (another lab user - a domain user in AD mode, a local user in
# workgroup mode - started by the worker with its password). Each LAB_STEP carries machine= so
# the host can tell the machines' reports apart.

# At run start in an AD lab, refresh group policy and pull any auto-enrollment certificates, so
# steps that expect a machine/user cert find one. Best-effort; works from Server 2012 R2 on.
function Update-LabPolicy($Cfg) {
    if ([string]$Cfg.mode -eq 'workgroup') { return }
    [void](Test-LabNative 'gpupdate.exe' @('/force'))
    # machine and (in this logged-on session) user auto-enrollment
    [void](Test-LabNative 'certutil.exe' @('-pulse'))
    [void](Test-LabNative 'certutil.exe' @('-user', '-pulse'))
    Send-WtlEvent 'LAB_POLICY' @('machine', [string]$Cfg.machine, 'state', 'refreshed')
}

# The run's vars (lab.json run.env) as a hashtable: WTL_NAME -> value.
function Get-LabRunEnv($Cfg) {
    $h = @{}
    if ($Cfg.run -ne $null -and $Cfg.run.env -ne $null) {
        foreach ($p in $Cfg.run.env.PSObject.Properties) { $h[[string]$p.Name] = [string]$p.Value }
    }
    return $h
}

function Invoke-LabMemberSteps($Cfg) {
    $run = $Cfg.run
    $machine = [string]$Cfg.machine
    if ($run -eq $null) { Send-WtlEvent 'LAB_RUN_DONE' @('machine', $machine, 'steps', 0) 'no run steps'; return 'done' }
    $steps = @($run.steps | Where-Object { $_ })
    $defWait = 60; if ($run.wait) { try { $defWait = [int]$run.wait } catch { } }

    Update-LabPolicy $Cfg
    Set-LabMounts $run.mounts
    # a run whose steps already ran (the machine rebooted, or was started again with the same
    # control disc): its mounts are set again, its steps do not run twice
    $done = Get-LabRunDoneFile $run
    if ($done -and (Test-Path -LiteralPath $done)) {
        Send-WtlEvent 'LAB_RUN_DONE' @('machine', $machine, 'steps', 0) 'the steps of this run already ran'
        return 'done'
    }
    # the run's vars, in the environment of every step started here (the logged-on user's);
    # the SYSTEM worker gets them with each request
    $runEnv = Get-LabRunEnv $Cfg
    foreach ($k in $runEnv.Keys) { [Environment]::SetEnvironmentVariable($k, $runEnv[$k], 'Process') }

    $n = 0
    foreach ($s in $steps) {
        $n++
        $stepWait = $defWait; if ($s.wait) { try { $stepWait = [int]$s.wait } catch { } }
        [void](Invoke-LabMultiStep $Cfg $machine $n $s $stepWait)
    }
    Send-WtlEvent 'LAB_RUN_DONE' @('machine', $machine, 'steps', $n)
    if ($done) { try { [System.IO.File]::WriteAllText($done, (Get-Date).ToString('o')) } catch { } }
    return 'done'
}

# C:\WTL\run\<run id>.done: written once a run's steps ran; $null for a run without an id.
function Get-LabRunDoneFile($Run) {
    $id = [string]$Run.id
    if (-not $id -or $id -notmatch '^[A-Za-z0-9._-]+$') { return $null }
    $dir = 'C:\WTL\run'
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    return (Join-Path $dir ($id + '.done'))
}

# Run one step on this machine. $S has: as (system|logon|user), user, password, path, args,
# keep_running. Reports LAB_STEP_START machine=.. as=.. n=.. script=.. timeout=.. first, then
# the step's output while it runs (OUTPUT stream=step<n>out|step<n>err), then
# LAB_STEP machine=.. as=.. n=.. script=.. exit=.. [secs=..].
function Invoke-LabMultiStep($Cfg, [string]$Machine, [int]$N, $S, [int]$TimeoutS) {
    $as = [string]$S.as_
    if (-not $as) { $as = [string]$S.'as' }   # defensive: ConvertFrom-Json key may be 'as_' or 'as'
    $path = [string]$S.path
    $argsLine = [string]$S.args
    $keep = $false; if ($S.keep_running) { $keep = [bool]$S.keep_running }
    # before anything that can fail: the host then knows which step was running
    Send-WtlEvent 'LAB_STEP_START' @('machine', $Machine, 'as', $as, 'n', $N, 'script', $path, 'timeout', $TimeoutS)
    $runDir = 'C:\WTL\run'
    if (-not (Test-Path $runDir)) { New-Item -ItemType Directory -Path $runDir -Force | Out-Null }
    $out = New-LabStream (Join-Path $runDir ("step$N.out")) "step${N}out" $LabStepCap
    $err = New-LabStream (Join-Path $runDir ("step$N.err")) "step${N}err" $LabStepCap

    $launch = Resolve-LabRun $path $argsLine $as
    if (-not $launch.ok) {
        $res = @{ ok = $false; error = $launch.error }
    } elseif ($as -eq 'logon') {
        # run in this machine's own interactive session (the logged-on user)
        $res = Invoke-LabStepForeground $N $launch $out $err $TimeoutS $keep
    } else {
        # 'system' or 'user': the SYSTEM worker runs it
        Use-LabWorker
        $req = New-LabSvcRun $Cfg $launch $as ([string]$S.user) ([string]$S.password) (Get-LabRunEnv $Cfg) $TimeoutS $out.path $err.path $keep
        $res = Invoke-LabSvcStep $req ($TimeoutS + 60) $out $err
    }
    if (-not $res.ok) {
        # a program that did not start has no output; anything already sent is ended
        if ($out.seq -gt 0) { Send-LabStream $out $true }
        if ($err.seq -gt 0) { Send-LabStream $err $true }
        Send-WtlEvent 'LAB_STEP' @('machine', $Machine, 'as', $as, 'n', $N, 'script', $path, 'exit', 'launchfail') ([string]$res.error)
        return 1
    }
    Send-LabStream $out $true
    Send-LabStream $err $true
    if ($res.running) {
        Send-WtlEvent 'LAB_STEP' @('machine', $Machine, 'as', $as, 'n', $N, 'script', $path, 'exit', 'running', 'secs', $res.secs)
        return 0
    }
    if ($res.timed_out) {
        Send-WtlEvent 'LAB_STEP' @('machine', $Machine, 'as', $as, 'n', $N, 'script', $path, 'exit', 'timeout', 'secs', $res.secs)
        return 2
    }
    Send-WtlEvent 'LAB_STEP' @('machine', $Machine, 'as', $as, 'n', $N, 'script', $path, 'exit', ([int]$res.exit), 'secs', $res.secs)
    return 0
}

# ---------------------------------------------------------------- output while a program runs
#
# A step's (or wtl exec's) stdout and stderr go to files; what a file has grown by is sent every
# tick as OUTPUT chunks, seq rising from 0 per stream and never sent again, and once the program
# ended one OUTPUT_END. The host files the chunks by seq, so an older guest that sends them all
# at the end gives the same result.

$LabChunk = 768
$LabStepCap = 262144   # output bytes sent per step stream (what agent.ps1's Send-Output sends)
$LabTickChunks = 8     # chunks per stream and tick while the program runs, so the waits stay on time

# The stream for the file $Path, sent as stream $Name, at most $Cap bytes. hold: an old file of
# the same name could not be deleted, so nothing is read until the worker has replaced it.
function New-LabStream([string]$Path, [string]$Name, [long]$Cap) {
    return @{ path = $Path; name = $Name; cap = $Cap; off = [long]0; seq = 0; total = [long]0; hold = $false }
}

# Send what the file $S.path has grown by since $S.off as OUTPUT chunks of stream $S.name, at
# most $Max chunks (0: all); with $Final, all of it and then OUTPUT_END. A held stream sends
# nothing, not even OUTPUT_END.
function Send-LabStream($S, [bool]$Final, [int]$Max = 0) {
    if ($S.hold) { return }
    $fs = $null
    try {
        if (Test-Path -LiteralPath $S.path) {
            $fs = New-Object System.IO.FileStream($S.path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, ([System.IO.FileShare]::ReadWrite -bor [System.IO.FileShare]::Delete))
            $S.total = [long]$fs.Length
            $want = [Math]::Min($S.total, [long]$S.cap)
            $sent = 0
            while ($S.off -lt $want) {
                if (-not $Final -and $Max -gt 0 -and $sent -ge $Max) { break }
                $n = [int][Math]::Min([long]$LabChunk, $want - $S.off)
                $buf = New-Object byte[] $n
                [void]$fs.Seek($S.off, [System.IO.SeekOrigin]::Begin)
                $got = $fs.Read($buf, 0, $n)
                if ($got -le 0) { break }
                Send-WtlEvent 'OUTPUT' @('stream', $S.name, 'seq', $S.seq) ([Convert]::ToBase64String($buf, 0, $got))
                $S.seq = $S.seq + 1
                $S.off = $S.off + $got
                $sent++
            }
        }
    } catch {
        # the program may still hold the file without read sharing: try again next time
    } finally {
        if ($fs -ne $null) { $fs.Dispose() }
    }
    if ($Final) {
        Send-WtlEvent 'OUTPUT_END' @('stream', $S.name, 'bytes', $S.total, 'sent', $S.off, 'truncated', ([int]($S.total -gt $S.off)))
    }
}

# Delete $S.path (an earlier run's output); if that fails, hold the stream.
function Clear-LabStream($S) {
    try {
        if (Test-Path -LiteralPath $S.path) { Remove-Item -LiteralPath $S.path -Force -ErrorAction Stop }
    } catch {
        # what the old file looked like, so a file the worker replaced is told apart
        try { $i = Get-Item -LiteralPath $S.path -Force -ErrorAction Stop; $S.oldw = $i.LastWriteTimeUtc.Ticks; $S.oldn = $i.Length } catch { }
        $S.hold = $true
    }
}

# A held stream whose old file is gone or changed since Clear-LabStream: the worker took the
# request and deleted it, so the file is this run's. (Before any answer, at the deadline.)
function Update-LabStreamHold($S) {
    if (-not $S.hold -or $S.oldw -eq $null) { return }
    $i = Get-Item -LiteralPath $S.path -Force -ErrorAction SilentlyContinue
    if ($i -eq $null -or $i.LastWriteTimeUtc.Ticks -ne $S.oldw -or $i.Length -ne $S.oldn) { $S.hold = $false }
}

# A step run by the SYSTEM worker: Invoke-SvcRequest's waits and answer, but the request is
# written here and the step's output ($So, $Se) sent while the worker runs it.
function Invoke-LabSvcStep($Req, [int]$TimeoutS, $So, $Se) {
    $TimeoutS = $TimeoutS * $script:LabSlow
    if (-not $script:SvcAnswered) { $TimeoutS = [Math]::Max($TimeoutS, $SvcStartS * $script:LabSlow) }
    if (-not (Test-Path $script:SvcDir)) { New-Item -ItemType Directory -Path $script:SvcDir -Force | Out-Null }
    # the worker deletes the old files only when it takes the request: until then this would
    # send them
    Clear-LabStream $So
    Clear-LabStream $Se
    $id = [Guid]::NewGuid().ToString('N')
    $reqPath = Join-Path $script:SvcDir ($id + '.req.json')
    $resPath = Join-Path $script:SvcDir ($id + '.res.json')
    Write-SvcRequest $reqPath $Req
    $start = [DateTime]::Now
    $deadline = $start.AddSeconds($TimeoutS)
    $told = $false
    while (-not (Test-Path -LiteralPath $resPath)) {
        if ([DateTime]::Now -ge $deadline) {
            # a held stream is still the old run's file unless the worker replaced it: then it is sent
            Update-LabStreamHold $So
            Update-LabStreamHold $Se
            Send-LabStream $So $true
            Send-LabStream $Se $true
            throw "the privileged worker did not answer within ${TimeoutS}s (is WTL-Svc running?)"
        }
        if (-not $script:SvcAnswered -and -not $told -and ([DateTime]::Now - $start).TotalSeconds -ge 30) {
            Send-LabPhase 'waiting for the SYSTEM worker (WTL-Svc) to start'
            $told = $true
        }
        Send-LabStream $So $false $LabTickChunks
        Send-LabStream $Se $false $LabTickChunks
        Start-Sleep -Milliseconds 300
    }
    $res = Read-SvcResult $resPath
    # the worker deleted the old files and started the program: the files are this run's now
    if ($res.ok) { $So.hold = $false; $Se.hold = $false }
    if (-not $script:SvcAnswered -and $told) {
        Send-LabPhase ('the SYSTEM worker answered after {0:N0}s' -f ([DateTime]::Now - $start).TotalSeconds)
    }
    $script:SvcAnswered = $true
    return $res
}

# ---------------------------------------------------------------- how a program is started
#
# What a step's `run` (or `wtl exec --run`) names, and how it is started:
#   a path with a drive   started by its type (below)
#   a cmd built-in        cmd.exe /d /c <name> <args>        ($LabBuiltins, as in src/labdef.rs)
#   any other name        looked up on the PATH, then started by its type
# By type:
#   .ps1        powershell.exe -NoProfile -ExecutionPolicy Bypass -File "<path>" <args>
#   .bat .cmd   cmd.exe /d /c ""<path>" <args>"
#   .msi        msiexec.exe /i "<path>" /qn /norestart <args>
#   any other   "<path>" <args>   (.exe, .com)
# The PATH is read from the registry at each start, so a program an earlier step installed is
# found: the machine's PATH, and for the logged-on user also that user's own. The result's
# file is always an .exe with its full path, and its argument line complete: the SYSTEM worker
# (C:\WTL\labsvc.ps1, part of the lab's disk, so maybe from an older wtl that picks a launcher
# by the extension itself) then runs it as it is. A program found on the PATH starts in the
# user's profile folder (C:\WTL\run as system, the public profile as another user); a path
# with a drive in its own folder.

$LabBuiltins = @('assoc', 'call', 'cd', 'chdir', 'cls', 'copy', 'date', 'del', 'dir', 'echo', 'erase', 'for', 'ftype',
                 'if', 'md', 'mkdir', 'mklink', 'move', 'path', 'popd', 'pushd', 'rd', 'ren', 'rename', 'rmdir', 'set',
                 'start', 'time', 'title', 'type', 'ver', 'verify', 'vol')
$LabRunExt = @('.exe', '.com', '.bat', '.cmd', '.ps1', '.msi')

# The environment's variables as a new logon would see them: this process's, then the
# machine's from the registry, then (with $WithUser) the user's. A program installed after this
# session's logon may have added a variable and a PATH entry naming it (%FOO_HOME%\bin).
$LabEnvKeyMachine = 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
$LabEnvKeyUser = 'HKCU:\Environment'

# A registry key's values, unexpanded: name -> text ({} if the key is missing).
function Get-LabRegEnv([string]$Key) {
    $h = @{}
    try {
        $k = Get-Item -LiteralPath $Key -ErrorAction Stop
        foreach ($n in $k.GetValueNames()) {
            if ($n) { $h[$n] = [string]$k.GetValue($n, '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames) }
        }
    } catch { }
    return $h
}

# $Text with each %NAME% replaced from $Vars (a PowerShell hashtable: names in any case); an
# unknown one stays as it is.
function Expand-LabEnvText([string]$Text, $Vars) {
    return [regex]::Replace($Text, '%([^%]+)%', {
        param($m)
        $n = $m.Groups[1].Value
        if ($Vars.ContainsKey($n)) { return [string]$Vars[$n] }
        return $m.Value
    })
}

# The PATH folders, fresh from the registry: the machine's, then (with $WithUser) the user's,
# each %NAME% expanded against the variables a new logon would have.
function Get-LabSearchPath([bool]$WithUser) {
    $vars = @{}
    foreach ($e in [Environment]::GetEnvironmentVariables('Process').GetEnumerator()) { $vars[[string]$e.Key] = [string]$e.Value }
    $layers = @(Get-LabRegEnv $LabEnvKeyMachine)
    if ($WithUser) { $layers += @(Get-LabRegEnv $LabEnvKeyUser) }
    foreach ($l in $layers) {
        foreach ($n in @($l.Keys)) {
            if ($n -ne 'Path') { $vars[$n] = Expand-LabEnvText $l[$n] $vars }
        }
    }
    $dirs = @()
    foreach ($l in $layers) {
        foreach ($d in ((Expand-LabEnvText ([string]$l['Path']) $vars) -split ';')) {
            $d = $d.Trim().Trim('"')
            if ($d) { $dirs += $d }
        }
    }
    return $dirs
}

# The first PATH folder holding $Name (a known extension), else $Name + .exe .com .bat .cmd
# (each folder in turn, as cmd does); '' if none.
function Find-LabOnPath([string]$Name, $Dirs) {
    $ext = [System.IO.Path]::GetExtension($Name).ToLowerInvariant()
    $cands = @($Name)
    if ($LabRunExt -notcontains $ext) { $cands = @(($Name + '.exe'), ($Name + '.com'), ($Name + '.bat'), ($Name + '.cmd')) }
    foreach ($d in @($Dirs)) {
        foreach ($c in $cands) {
            $p = ''
            try { $p = [System.IO.Path]::Combine($d, $c) } catch { continue }
            if (Test-Path -LiteralPath $p -PathType Leaf) { return $p }
        }
    }
    return ''
}

# How to start $Run with $ArgsLine as $As (logon|system|user): @{ ok; error; file; argLine;
# cwd; searchPath } (searchPath: the PATH the program gets, ';'-joined).
function Resolve-LabRun([string]$Run, [string]$ArgsLine, [string]$As) {
    $sys = Join-Path $env:SystemRoot 'System32'
    $cmd = Join-Path $sys 'cmd.exe'
    $dirs = @(Get-LabSearchPath ($As -eq 'logon'))
    $r = @{ ok = $true; error = ''; file = ''; argLine = ''; cwd = ''; searchPath = ($dirs -join ';') }
    $tail = ''; if ($ArgsLine) { $tail = ' ' + $ArgsLine }
    $Run = $Run.Replace('/', '\')
    if ($As -eq 'logon') { $r.cwd = $env:USERPROFILE }
    elseif ($As -eq 'system') { $r.cwd = 'C:\WTL\run' }
    else { $r.cwd = $env:PUBLIC }
    if ($Run -match '^[A-Za-z]:\\') {
        $path = $Run
        $r.cwd = [System.IO.Path]::GetDirectoryName($path)
        if (-not $r.cwd) { $r.cwd = $path.Substring(0, 3) }
    } elseif ($Run.StartsWith('\\')) {
        # a UNC path (wtl exec only): cmd cannot start in a share, so the default folder
        $path = $Run
    } else {
        if ($LabBuiltins -contains $Run.ToLowerInvariant()) {
            $r.file = $cmd; $r.argLine = '/d /c ' + $Run + $tail
            return $r
        }
        $path = Find-LabOnPath $Run $dirs
        if (-not $path) {
            $r.ok = $false
            $r.error = "'$Run' is not a cmd built-in, and not found on the PATH ($($r.searchPath))"
            return $r
        }
    }
    $ext = [System.IO.Path]::GetExtension($path).ToLowerInvariant()
    if ($ext -eq '.ps1') {
        $r.file = Join-Path $sys 'WindowsPowerShell\v1.0\powershell.exe'
        $r.argLine = '-NoProfile -ExecutionPolicy Bypass -File "' + $path + '"' + $tail
    } elseif ($ext -eq '.bat' -or $ext -eq '.cmd') {
        $r.file = $cmd; $r.argLine = '/d /c ""' + $path + '"' + $tail + '"'
    } elseif ($ext -eq '.msi') {
        $r.file = Join-Path $sys 'msiexec.exe'; $r.argLine = '/i "' + $path + '" /qn /norestart' + $tail
    } else {
        $r.file = $path; $r.argLine = $ArgsLine
    }
    return $r
}

# The SYSTEM worker's request to start $Launch (from Resolve-LabRun) as system, or as another
# lab user ($As 'user'). As system it gets the fresh machine PATH; another user's logon makes
# its own environment.
function New-LabSvcRun($Cfg, $Launch, [string]$As, [string]$User, [string]$Password, $EnvH, [int]$TimeoutS, [string]$Out, [string]$Err, [bool]$Keep) {
    $envR = @{}
    foreach ($k in @($EnvH.Keys)) { $envR[$k] = $EnvH[$k] }
    if ($As -ne 'user' -and $Launch.searchPath) { $envR['PATH'] = $Launch.searchPath }
    $req = @{ action = 'run'; path = $Launch.file; cwd = $Launch.cwd; timeout = $TimeoutS; out = $Out; err = $Err;
              args = $Launch.argLine; keep_running = $Keep; env = $envR }
    if ($As -eq 'user') {
        $req['user'] = $User
        $req['password'] = $Password
        # a domain user in an AD lab, a local account ('.') in a workgroup
        $req['domain'] = [string]$Cfg.netbios
        if ([string]$Cfg.mode -eq 'workgroup') { $req['domain'] = '.' }
    }
    return $req
}

# Start $Launch (from Resolve-LabRun) in this (logged-on) session with stdout/stderr to files
# and an empty stdin, and the fresh PATH and $EnvH in its environment; returns the process.
function Start-LabLaunch($Launch, [string]$Out, [string]$Err, $EnvH) {
    $runDir = 'C:\WTL\run'
    # its input: empty, and its own, since a program left running holds the file. Those of programs
    # that ended are cleared away here.
    Get-ChildItem -LiteralPath $runDir -Filter '*.in' -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
    $inF = Join-Path $runDir ([Guid]::NewGuid().ToString('N') + '.in')
    foreach ($f in @($Out, $Err)) { if (Test-Path $f) { Remove-Item $f -Force } }
    [System.IO.File]::WriteAllText($inF, '')
    $sp = @{ FilePath = $Launch.file; PassThru = $true; NoNewWindow = $true;
             RedirectStandardOutput = $Out; RedirectStandardError = $Err; RedirectStandardInput = $inF }
    if ($Launch.cwd -and (Test-Path -LiteralPath $Launch.cwd)) { $sp['WorkingDirectory'] = $Launch.cwd }
    if ($Launch.argLine) { $sp['ArgumentList'] = $Launch.argLine }
    $set = @{}
    foreach ($k in @($EnvH.Keys)) { $set[$k] = $EnvH[$k] }
    if ($Launch.searchPath) { $set['PATH'] = $Launch.searchPath }
    $old = @{}
    foreach ($k in $set.Keys) { $old[$k] = [Environment]::GetEnvironmentVariable($k, 'Process'); [Environment]::SetEnvironmentVariable($k, $set[$k], 'Process') }
    try { $proc = Start-Process @sp } finally { foreach ($k in $old.Keys) { [Environment]::SetEnvironmentVariable($k, $old[$k], 'Process') } }
    try { $null = $proc.Handle } catch { }
    return $proc
}

# Run a step in the current (logged-on) session, capturing its stdout/stderr to the files of
# the streams $Out and $Err (New-LabStream), whose growth is sent while it runs. With $Keep, a
# program still running at the deadline is left running and counts as "running".
function Invoke-LabStepForeground([int]$N, $Launch, $Out, $Err, [int]$TimeoutS, [bool]$Keep) {
    $t0 = [DateTime]::Now
    $proc = $null
    try { $proc = Start-LabLaunch $Launch $Out.path $Err.path @{} } catch { return @{ ok = $false; error = $_.Exception.Message } }
    $deadline = $t0.AddSeconds([Math]::Max(5, $TimeoutS))
    $timedOut = $false
    while (-not $proc.HasExited) {
        if ([DateTime]::Now -ge $deadline) { $timedOut = $true; break }
        Send-LabStream $Out $false $LabTickChunks
        Send-LabStream $Err $false $LabTickChunks
        Start-Sleep -Milliseconds 250
    }
    $secs = [Math]::Round(([DateTime]::Now - $t0).TotalSeconds, 1)
    if ($timedOut -and $Keep) { return @{ ok = $true; running = $true; secs = $secs } }
    if ($timedOut) { Stop-Tree $proc; Start-Sleep -Seconds 1; return @{ ok = $true; timed_out = $true; secs = $secs } }
    return @{ ok = $true; exit = (Get-ExitCodeSafe $proc); secs = $secs }
}

# ---------------------------------------------------------------- wtl exec
#
# `wtl exec` runs one command on a machine that is up. The host has no other way into a booted
# guest, so it changes a disc: a run or `up` gives every machine one more CD drive (label
# WTLEXEC) whose \WTLEXEC.JSON is a request, and `wtl exec` puts a new disc in it over QMP (after
# refreshing the mounted drives' discs from their host folders). Once its steps are done, or at
# once on `wtl up`, lab.ps1 stays here and watches for a request with a new id:
#   {"id", "path", "args", "as_": "logon|system|user", "user", "password", "timeout",
#    "letters": ["X"], "env": {...}, "script", "at"}     or     {"id", "cancel": "<the id to stop>"}
# With "script", the PowerShell in it is what runs, in the folder "at", in place of "path".
# It reports LAB_EXEC_START, by when it has read the disc, so the host may put the next one in:
# commands run side by side (LAB_EXEC_READY says many=1). It sets the drive letters again, runs
# the command like a step, sends its output while it runs (OUTPUT stream=x<id>out|x<id>err) and
# ends with LAB_EXEC_DONE id= exit=N|timeout|launchfail|cancelled secs=. A cancel is reported
# as read with LAB_EXEC_CANCEL id=.

$ExecFile = 'WTLEXEC.JSON'
$ExecCap = 8388608   # output bytes sent per stream
$script:ExecLast = ''
# The commands that run, one hashtable each: id, t0, timeout, deadline, out and err (streams),
# proc (a process of this session's) or sid (the worker's request), cancelled, script (its file)
$script:ExecOn = @()

# How a script runs: whole, up to its first error, which PowerShell says on stderr and ends with
# exit 1; else it ends with the exit code of its last program. (No try around it: inside one, a
# script that sets $ErrorActionPreference to Continue would still stop at some errors.)
$ExecRunner = @'
param([string]$Script, [string]$At)
$ProgressPreference = 'SilentlyContinue'
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false } catch { }
if ($At -and (Test-Path -LiteralPath $At)) { Set-Location -LiteralPath $At }
$ErrorActionPreference = 'Stop'
$global:LASTEXITCODE = 0
& $Script
exit $LASTEXITCODE
'@

# The request on the exec drive, or $null (no drive, no request, a disc being changed).
function Read-LabExecRequest {
    foreach ($d in [System.IO.DriveInfo]::GetDrives()) {
        try {
            if ($d.DriveType -ne 'CDRom' -or -not $d.IsReady) { continue }
            $p = Join-Path $d.RootDirectory.FullName $ExecFile
            if (Test-Path -LiteralPath $p) { return ([System.IO.File]::ReadAllText($p) | ConvertFrom-Json) }
        } catch { }
    }
    return $null
}

# Give drive $Letter its letter again (its disc was just changed; Windows may need a moment to
# see the new one).
function Set-LabExecMount([string]$Letter, [string]$Reserved) {
    $until = [DateTime]::Now.AddSeconds(30 * $script:LabSlow)
    while ($true) {
        $res = Invoke-SvcRequest @{ action = 'mount'; letter = $Letter; reserved = $Reserved }
        if ($res.ok) { return }
        if ([DateTime]::Now -ge $until) { throw "mount ${Letter}: failed: $($res.error)" }
        Start-Sleep -Seconds 1
    }
}

# The files of a script that runs: the script, and what runs it. Returns the program to start.
function New-LabExecScript([string]$Id, [string]$Text, [string]$At, [string]$As) {
    $utf8 = New-Object System.Text.UTF8Encoding $true   # with its mark, or PowerShell reads it as ANSI
    $runner = 'C:\WTL\run\exec-runner.ps1'
    if (-not (Test-Path -LiteralPath $runner) -or [System.IO.File]::ReadAllText($runner) -cne $ExecRunner) {
        [System.IO.File]::WriteAllText($runner, $ExecRunner, $utf8)
    }
    $file = "C:\WTL\run\exec-$Id.ps1"
    [System.IO.File]::WriteAllText($file, $Text, $utf8)
    $launch = Resolve-LabRun $runner ('"' + $file + '" "' + $At.Replace('\', '/') + '"') $As
    $launch.script = $file
    return $launch
}

# Start one exec request's command: it is reported, and among $script:ExecOn unless it could not
# be started. Never throws.
function Start-LabExec($Cfg, $Req) {
    $id = [string]$Req.id
    $as = [string]$Req.as_
    if (-not $as) { $as = 'logon' }
    $path = [string]$Req.path
    $timeout = 600; if ($Req.timeout) { try { $timeout = [int]$Req.timeout } catch { } }
    Send-WtlEvent 'LAB_EXEC_START' @('id', $id, 'machine', [string]$Cfg.machine, 'as', $as, 'path', $path)
    $t0 = [DateTime]::Now
    $runDir = 'C:\WTL\run'
    $e = @{ id = $id; t0 = $t0; timeout = $timeout; deadline = $t0.AddSeconds([Math]::Max(5, $timeout)); proc = $null; sid = ''; script = ''; cancelled = $false;
            out = (New-LabStream (Join-Path $runDir "exec-$id.out") "x${id}out" $ExecCap);
            err = (New-LabStream (Join-Path $runDir "exec-$id.err") "x${id}err" $ExecCap) }
    try {
        if (-not (Test-Path $runDir)) { New-Item -ItemType Directory -Path $runDir -Force | Out-Null }
        $letters = @($Req.letters | Where-Object { $_ } | ForEach-Object { ([string]$_).ToUpper() })
        if ($letters.Count -or $as -ne 'logon') { Use-LabWorker }
        foreach ($l in $letters) { Set-LabExecMount $l (-join $letters) }
        # the boot's run vars, then the request's own
        $envH = Get-LabRunEnv $Cfg
        if ($Req.env -ne $null) { foreach ($p in $Req.env.PSObject.Properties) { $envH[[string]$p.Name] = [string]$p.Value } }
        if ([string]$Req.script) {
            $launch = New-LabExecScript $id ([string]$Req.script) ([string]$Req.at) $as
            $e.script = $launch.script
        } else {
            $launch = Resolve-LabRun $path ([string]$Req.args) $as
        }
        if (-not $launch.ok) { throw $launch.error }
        if ($as -eq 'logon') {
            $e.proc = Start-LabLaunch $launch $e.out.path $e.err.path $envH
        } else {
            # system, or another lab user: the SYSTEM worker runs it; the request is written here
            # (not with Invoke-SvcRequest, which blocks) so the output can be sent while it runs
            $run = New-LabSvcRun $Cfg $launch $as ([string]$Req.user) ([string]$Req.password) $envH $timeout $e.out.path $e.err.path $false
            if (-not (Test-Path $script:SvcDir)) { New-Item -ItemType Directory -Path $script:SvcDir -Force | Out-Null }
            $sid = [Guid]::NewGuid().ToString('N')
            Write-SvcRequest (Join-Path $script:SvcDir ($sid + '.req.json')) $run
            $e.sid = $sid
        }
        $script:ExecOn = @($script:ExecOn) + $e
    } catch {
        Complete-LabExec $Cfg $e 'launchfail' $_.Exception.Message
    }
}

# A command's end: the rest of its output, how it ended, and its script gone.
function Complete-LabExec($Cfg, $E, [string]$Exit, [string]$Note) {
    $script:ExecOn = @($script:ExecOn | Where-Object { $_.id -ne $E.id })
    Send-LabStream $E.out $true
    Send-LabStream $E.err $true
    $secs = [Math]::Round(([DateTime]::Now - $E.t0).TotalSeconds, 1)
    Send-WtlEvent 'LAB_EXEC_DONE' @('id', $E.id, 'machine', [string]$Cfg.machine, 'exit', $Exit, 'secs', $secs) $Note
    if ($E.script) { Remove-Item -LiteralPath $E.script -Force -ErrorAction SilentlyContinue }
}

# One look at a command that runs: its end, or what it printed since the last look.
function Update-LabExec($Cfg, $E) {
    $now = [DateTime]::Now
    if ($E.proc -ne $null) {
        if ($E.proc.HasExited) { Complete-LabExec $Cfg $E ([string](Get-ExitCodeSafe $E.proc)) ''; return }
        if ($E.cancelled -or $now -ge $E.deadline) {
            Stop-Tree $E.proc
            Start-Sleep -Seconds 1
            $exit = 'timeout'; if ($E.cancelled) { $exit = 'cancelled' }
            Complete-LabExec $Cfg $E $exit ''
            return
        }
    } else {
        $resPath = Join-Path $script:SvcDir ($E.sid + '.res.json')
        if (Test-Path -LiteralPath $resPath) {
            $res = Read-SvcResult $resPath
            if (-not $res.ok) { Complete-LabExec $Cfg $E 'launchfail' ([string]$res.error) }
            elseif ($res.timed_out) { Complete-LabExec $Cfg $E 'timeout' '' }
            elseif ($E.cancelled) { Complete-LabExec $Cfg $E 'cancelled' '' }
            else { Complete-LabExec $Cfg $E ([string][int]$res.exit) '' }
            return
        }
        if ($now -ge $E.deadline.AddSeconds(120 * $script:LabSlow)) {
            Complete-LabExec $Cfg $E 'launchfail' 'the SYSTEM worker did not answer (is WTL-Svc running?)'
            return
        }
    }
    Send-LabStream $E.out $false $LabTickChunks
    Send-LabStream $E.err $false $LabTickChunks
}

# Stop the command $Id; its end is reported once it is stopped. (Nothing to do for one that ended.)
function Stop-LabExec([string]$Id) {
    foreach ($e in @($script:ExecOn | Where-Object { $_.id -eq $Id })) {
        $e.cancelled = $true
        if ($e.proc -ne $null) { continue }
        if ($script:SvcOwn) { [void](Invoke-SvcRequest @{ action = 'stop'; id = $e.sid }); continue }
        # the process is SYSTEM's, and a worker from an older wtl stops none
        Send-LabPhase "exec ${Id}: a system/user command cannot be stopped from here; it runs until its timeout ($($e.timeout)s)"
    }
}

# After the steps (or on `wtl up`): take exec requests, forever.
function Watch-LabExec($Cfg) {
    # a request still in the drive from before a reboot is not run again
    $r = Read-LabExecRequest
    if ($r -ne $null) { $script:ExecLast = [string]$r.id }
    Send-WtlEvent 'LAB_EXEC_READY' @('machine', [string]$Cfg.machine, 'many', 1)
    $next = [DateTime]::Now
    while ($true) {
        try {
            if ([DateTime]::Now -ge $next) {
                $next = [DateTime]::Now.AddMilliseconds(500)
                $r = Read-LabExecRequest
                if ($r -ne $null -and [string]$r.id -and [string]$r.id -ne $script:ExecLast) {
                    $script:ExecLast = [string]$r.id
                    if ([string]$r.cancel) {
                        Send-WtlEvent 'LAB_EXEC_CANCEL' @('id', [string]$r.id, 'machine', [string]$Cfg.machine)
                        Stop-LabExec ([string]$r.cancel)
                    } else {
                        Start-LabExec $Cfg $r
                    }
                }
            }
            foreach ($e in @($script:ExecOn)) {
                try { Update-LabExec $Cfg $e } catch { Complete-LabExec $Cfg $e 'launchfail' $_.Exception.Message }
            }
        } catch {
            Send-LabPhase ('exec: ' + $_.Exception.Message)
        }
        if (@($script:ExecOn).Count) { Start-Sleep -Milliseconds 250 } else { Start-Sleep -Milliseconds 500 }
    }
}

# ---------------------------------------------------------------- renames

# The boot that renames an environment's machines (wtl up LAB --new --rename). The disc's
# "rename": from, to (the same on a machine that only gets new certificates), ca, ca_name, dhcp,
# iis_site_path, reenroll, reenroll_user, admin (the rest needs the domain Administrator's
# session), peers (the DC only). Driven by what the machine is now, so every reboot simply
# continues: its current name, the phase in C:\WTL\lab-state.json. The privileged parts of a
# member run in rename.ps1 (on this disc) as SYSTEM through the worker; the DC's logon is the
# domain Administrator, so it does its part itself.
#   workgroup machine, member: renamed (a workgroup's autologon realm too), 1 reboot
#   DC: netdom adds the new name and makes it primary, reboot, then removes the old one
#   a CA host: its CA uninstalled, renamed, then logged on as the domain Administrator (phase
#     rename-admin, like the build's configure) to install the CA again, back to its user
#   then: DHCP authorized under the new name, the IIS page, the machine's certificates (and,
#     with a new CA, the user's) requested again; LAB_RENAMED
# Returns 'renamed' (go on as on any boot) or 'reboot'.
function Invoke-LabRename($Cfg, [string]$LabDir) {
    $rn = $Cfg.rename
    $to = [string]$rn.to
    $from = [string]$rn.from
    $dc = ([string]$Cfg.role -eq 'dc')
    if ((Get-LabPhase) -eq 'rename-admin') {
        # logged on as the domain Administrator: what needs the domain's rights
        Send-LabPhase "renamed to $env:COMPUTERNAME; as the domain Administrator now"
        if ($rn.ca) { Install-LabAdCs $Cfg -Again }
        if ($rn.dhcp) { Update-LabDhcpName $Cfg $from }
        $user = [string]$Cfg.logon_user; $pass = [string]$Cfg.logon_password
        if (-not $user) { $user = 'Administrator'; $pass = [string]$Cfg.admin_password }
        Set-LabAutoLogon ([string]$Cfg.netbios) $user $pass
        Set-LabPhase 'joined'
        Send-WtlEvent 'LAB_REBOOT' @('phase', 'rename-admin')
        Restart-Computer -Force
        return 'reboot'
    }
    if ($env:COMPUTERNAME -ne $to) {
        Send-LabPhase "renaming this computer $env:COMPUTERNAME -> $to"
        if ($dc) {
            Set-LabShutdownFriendly
            if ($rn.ca) { Uninstall-LabCa }
            $fqdn = "$to.$($Cfg.domain)"
            $have = (& netdom.exe computername "$env:COMPUTERNAME" /enumerate:alternatenames 2>&1 | Out-String)
            if ($have -notmatch [regex]::Escape($fqdn)) { Invoke-LabNetdom @('computername', $env:COMPUTERNAME, "/add:$fqdn") }
            Invoke-LabNetdom @('computername', $env:COMPUTERNAME, "/makeprimary:$fqdn")
            Send-WtlEvent 'LAB_REBOOT' @('phase', 'rename')
            Restart-Computer -Force
            return 'reboot'
        }
        if ([string]$Cfg.mode -ne 'workgroup') { Wait-LabDc $Cfg }
        $res = Invoke-LabRenameScript $Cfg $LabDir 'rename'
        if (-not $res.ok -or [int]$res.exit -ne 0) { throw "renaming to ${to} failed: $(Get-LabRenameError $res)" }
        Send-WtlEvent 'LAB_REBOOT' @('phase', 'rename')
        return 'reboot'
    }
    # renamed: what depends on the name
    if ($dc) {
        if ($from -ne $to) {
            $old = "$from.$($Cfg.domain)"
            # right after the boot AD may not answer yet: retry
            for ($i = 1; $i -le 30; $i++) {
                $have = (& netdom.exe computername "$env:COMPUTERNAME" /enumerate:alternatenames 2>&1 | Out-String)
                if ($have -notmatch [regex]::Escape($old)) { break }
                & netdom.exe computername "$env:COMPUTERNAME" "/remove:$old" 2>&1 | Out-Null
                Start-Sleep -Seconds 10
            }
            if ($rn.ca) { Install-LabAdCs $Cfg -Again }
            if ($rn.dhcp) { Update-LabDhcpName $Cfg $from }
            if ([string]$rn.iis_site_path) { Write-LabIisPage ([string]$rn.iis_site_path) }
            [void](Test-LabNative 'ipconfig.exe' @('/registerdns'))
        }
    } else {
        $res = Invoke-LabRenameScript $Cfg $LabDir 'finish'
        if (-not $res.ok -or [int]$res.exit -ne 0) { Send-LabPhase "after the rename: $(Get-LabRenameError $res)" }
        if ($rn.reenroll_user) {
            # this session's user: the old CA's certificates go, the new CA's come at the pulse
            Remove-LabCertsFrom 'CurrentUser' ([string]$rn.ca_name)
            [void](Test-LabNative 'certutil.exe' @('-user', '-pulse'))
        }
    }
    Send-WtlEvent 'LAB_RENAMED' @('machine', [string]$Cfg.machine, 'from', $from, 'to', $env:COMPUTERNAME)
    return 'renamed'
}

# netdom.exe, retried for a while (AD Web Services and DNS are slow right after a boot)
function Invoke-LabNetdom([string[]]$Arguments) {
    $last = ''
    for ($i = 1; $i -le 20; $i++) {
        $out = & netdom.exe @Arguments 2>&1 | Out-String
        if ($LASTEXITCODE -eq 0) { return }
        $last = "exit $LASTEXITCODE $($out.Trim())"
        Start-Sleep -Seconds 15
    }
    throw "netdom $($Arguments -join ' ') failed: $last"
}

# Uninstall this machine's CA (before its host is renamed); its role binaries stay.
function Uninstall-LabCa {
    Import-Module ADCSDeployment -ErrorAction SilentlyContinue
    Send-LabPhase 'uninstalling the CA, to install it again under the new name'
    try { Uninstall-AdcsCertificationAuthority -Force -ErrorAction Stop | Out-Null } catch {
        if ("$($_.Exception.Message)" -notmatch 'not installed|0x80070002') { throw "uninstalling the CA: $($_.Exception.Message)" }
    }
}

# Authorize this machine's DHCP server in AD under its new name (and drop the old one).
function Update-LabDhcpName($Cfg, [string]$From) {
    $domain = [string]$Cfg.domain
    try { Remove-DhcpServerInDC -DnsName "$From.$domain" -IPAddress ([string]$Cfg.ip) -ErrorAction Stop } catch { }
    Add-DhcpServerInDC -DnsName "$env:COMPUTERNAME.$domain" -IPAddress ([string]$Cfg.ip) -ErrorAction Stop
    try { Restart-Service dhcpserver -Force -ErrorAction Stop } catch { }
    Send-LabPhase "DHCP authorized as $env:COMPUTERNAME.$domain"
}

# Delete the certificates issued by the CA CaName from a store's My (CurrentUser or
# LocalMachine), so the next auto-enrollment pulse requests them under the new name / CA.
function Remove-LabCertsFrom([string]$Location, [string]$CaName) {
    if (-not $CaName) { return }
    $store = New-Object System.Security.Cryptography.X509Certificates.X509Store('My', $Location)
    $store.Open('ReadWrite')
    try {
        foreach ($c in @($store.Certificates)) {
            if ($c.Issuer -match ('CN=' + [regex]::Escape($CaName) + '(,|$)')) { $store.Remove($c) }
        }
    } finally { $store.Close() }
}

# Run rename.ps1 (on this disc) as SYSTEM through the worker: -Mode rename | finish.
function Invoke-LabRenameScript($Cfg, [string]$LabDir, [string]$Mode) {
    $runDir = 'C:\WTL\run'
    if (-not (Test-Path $runDir)) { New-Item -ItemType Directory -Path $runDir -Force | Out-Null }
    $req = @{ action = 'run'; path = (Join-Path $LabDir 'rename.ps1'); args = ('-Mode ' + $Mode + ' -LabDir "' + $LabDir + '"');
              cwd = $runDir; timeout = 1800; out = (Join-Path $runDir "rename-$Mode.out"); err = (Join-Path $runDir "rename-$Mode.err");
              keep_running = $false }
    return (Invoke-SvcRequest $req 1900)
}

function Get-LabRenameError($Res) {
    if (-not $Res.ok) { return [string]$Res.error }
    $e = ''
    foreach ($f in @('C:\WTL\run\rename-rename.err', 'C:\WTL\run\rename-finish.err')) {
        try { $e += [System.IO.File]::ReadAllText($f) } catch { }
    }
    return "exit $($Res.exit) $($e.Trim())"
}

# The DC, at the end of a rename: once every renamed member registered its new name in DNS,
# delete the members' old records (a renamed computer does not remove them), and its own old one
# (netdom removes the old name from AD, not its A record; only now, when no member needs to find
# the DC through a record that may still name it), LAB_DNS_CLEAN.
function Clear-LabRenamedDns($Cfg) {
    $peers = @($Cfg.rename.peers.PSObject.Properties)
    $own = ([string]$Cfg.rename.from -ne [string]$Cfg.rename.to)
    if ($peers.Count -eq 0 -and -not $own) { return }
    $zone = [string]$Cfg.domain
    $deadline = (Get-Date).AddMinutes(60)
    foreach ($p in $peers) {
        $old = [string]$p.Name; $new = [string]$p.Value
        while (-not (Get-DnsServerResourceRecord -ZoneName $zone -Name $new -RRType A -ErrorAction SilentlyContinue)) {
            if ((Get-Date) -ge $deadline) { throw "$new did not register in DNS within 60 min" }
            Start-Sleep -Seconds 10
        }
        Remove-DnsServerResourceRecord -ZoneName $zone -Name $old -RRType A -Force -ErrorAction SilentlyContinue
    }
    $removed = @($peers | ForEach-Object { $_.Name })
    if ($own) {
        Remove-DnsServerResourceRecord -ZoneName $zone -Name ([string]$Cfg.rename.from) -RRType A -Force -ErrorAction SilentlyContinue
        $removed += [string]$Cfg.rename.from
    }
    Send-WtlEvent 'LAB_DNS_CLEAN' @('removed', ($removed -join ','))
}

function Invoke-LabMulti($Cfg, [string]$LabDir) {
    # the boot that renames an environment's machines: first the rename, then as on any boot
    if ($Cfg.rename -ne $null) {
        $r = Invoke-LabRename $Cfg $LabDir
        if ($r -ne 'renamed') { return $r }
    }
    $role = [string]$Cfg.role
    if ($role -eq 'dc') {
        # the DC uses the same promotion path; Invoke-LabDc reads domain/netbios/users/ip/dc_ip
        $r = Invoke-LabDc $Cfg $LabDir
        if ($r -ne 'ready') { return $r }
        # the DC also needs the SYSTEM worker baked, so it can run its own steps
        Register-LabSvc $LabDir
        if ($Cfg.rename -ne $null) { Clear-LabRenamedDns $Cfg }
        if ($Cfg.run -ne $null) { return (Invoke-LabMemberSteps $Cfg) }
        return 'ready'
    }
    if ($role -ne 'member') { throw "unknown role '$role' in lab.json" }
    # a member: join + autologon (phase 'new'), else it is logged on -> ready / run steps
    $r = Invoke-LabClient $Cfg $LabDir
    if ($r -ne 'ready') { return $r }
    # the 0-state build: the finished machine is frozen; the host powers it off via ACPI (a plain
    # domain user may not call Stop-Computer; ShutdownWithoutLogon covers it)
    if ($Cfg.shutdown_when_ready) { Send-WtlEvent 'LAB_IDLE'; return 'reboot' }
    if ($Cfg.run -ne $null) { return (Invoke-LabMemberSteps $Cfg) }
    return 'ready'
}

# ================================================================ entry

function Invoke-Lab([string]$LabDir) {
    try {
        $script:LabDir = $LabDir
        $cfg = [System.IO.File]::ReadAllText((Join-Path $LabDir 'lab.json')) | ConvertFrom-Json
        Send-WtlEvent 'LAB_START' @('role', $cfg.role, 'phase', (Get-LabPhase), 'user', "$env:USERDOMAIN\$env:USERNAME")
        if ([string]$cfg.fmt -ne 'multi') { throw "lab.json fmt '$($cfg.fmt)' is not supported (this lab.ps1 reads fmt=multi; rebuild with the current lab)" }
        if ($cfg.slow) { try { $script:LabSlow = [Math]::Max(1, [int]$cfg.slow) } catch { } }
        $r = Invoke-LabMulti $cfg $LabDir
        # a run or `wtl up` with an exec drive: stay and take `wtl exec` commands
        if ($cfg.exec -and ($r -eq 'done' -or $r -eq 'ready')) { Watch-LabExec $cfg }
        return $r
    } catch {
        $msg = $_.Exception.Message
        try { $msg = "$msg (line $($_.InvocationInfo.ScriptLineNumber))" } catch { }
        Send-WtlEvent 'LAB_FAIL' @() $msg
        # the machine stays up for a look (a failed rename, a failed step): it still takes
        # `wtl exec` commands when it has the exec drive
        if ($cfg -ne $null -and $cfg.exec) { try { Watch-LabExec $cfg } catch { } }
        return 'fail'
    }
}
