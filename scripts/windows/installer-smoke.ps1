# Smoke-test the OpenPiso Windows installers on a single machine.
#
# This installs OpenPiso Admin and Client on THIS machine and starts them, so
# run it only on a disposable machine (a CI runner or a throwaway VM). It must
# run in an ELEVATED PowerShell (the Client installs per machine with a
# service), and ports 3210 and 8080 must be free:
#   powershell -ExecutionPolicy Bypass -File .\installer-smoke.ps1 -InstallerDir dist\installers
#
# It checks that the Admin installs, adds its firewall rules, and serves an
# unconfigured Web Admin; that the Client installs with a running Guard; and
# that the Client's heartbeat shows up as a Pending PC with the right Approval
# Code. It approves the PC only for the Client Update leg (below). A JSON report
# lands in -OutDir either way.
#
# Client Update leg (ADR-0095), only when -UpdateKey and -OlderClientDir are
# both given: the Client installed in step 4 is the OLDER build from
# -OlderClientDir, whose Guard was compiled with the public half of -UpdateKey
# (OPENPISO_UPDATE_PUBKEY). After the Pending PC check, the leg approves the PC
# (the Client reports its Admin endpoint to the Guard only after an accepted
# heartbeat), the current Client installer from -InstallerDir is signed with
# -UpdateKey and offered by the running Admin. The leg first withdraws the
# version (signature removed) once the Guard has downloaded it, and checks the
# Guard stands down without touching the Client. Then a forced abort: with the
# Guard's image held open the installer must abort, and the Guard must stay up
# and bring the Client back. It then restores the signature and watches the
# Guard replace itself and the Client, with the Update Cover in every timeline
# sample from the Client's exit to its return,
# and keeps a timeline and the Guard's log lines in -OutDir as evidence. A
# throwaway standard (non-admin) local user then tries, before and after the
# update, every way to plant, replace or modify a file in the staging folder
# the Guard runs the installer from; each attempt must be denied.
# First the Admin carries the older Client itself, signed (a release that
# changed nothing in the Client): the PC on that version must stay unmarked,
# and the Guard must make no attempt and leave the Client's process alone.
# Before the genuine update, the Admin offers three bad payloads, each to a
# freshly restarted Guard and Client: the current installer signed with a key
# made in this run, the installer cut in half with its genuine signature, and a
# signature file over the Guard's size limit. Each must be rejected with its
# reason logged, the Client must keep its process and the Update Cover must
# never appear, and the failure must count as one attempt in attempt.json;
# after the first, the Guard must hold instead of retrying.
#
# Locked downgrade leg (#69), when -NewerClientDir is also given: a NEWER
# Client is installed by hand over the updated one, and its Guard downgrades it
# to the Admin's version while this script holds openpiso-client.exe open
# without write sharing. The silent installer skips that file and exits 0, so
# the new Guard must log that the Client is still not on the named version,
# report the failure on its poll (the PC list marks it), and not retry inside
# the hold. The script then ages the attempt record (it cannot wait out the
# 10-minute hold inside the 300 s shutdown grace): at the attempt bound the
# Guard gives up; below it the next poll repairs the Client and clears the record.

param(
    [Parameter(Mandatory = $true)]
    [string]$InstallerDir,
    [string]$OutDir = "smoke-out",
    [string]$UpdateKey,
    [string]$UpdateKeyPassword,
    [string]$OlderClientDir,
    [string]$NewerClientDir
)

$ErrorActionPreference = "Stop"

$webAdmin = "http://127.0.0.1:8080/web-admin"
$adminExe = "$env:LOCALAPPDATA\OpenPiso Central Terminal\openpiso-admin.exe"
$clientExe = "$env:ProgramFiles\OpenPiso Client\openpiso-client.exe"
$guardService = "OpenPisoClientGuard"
$guardExe = "$env:ProgramFiles\OpenPiso Client\resources\client-guard.exe"
$guardLogDir = "$env:ProgramData\OpenPiso\logs"
$installDir = "$env:ProgramFiles\OpenPiso Client"
$stagingDir = Join-Path $installDir "update"
$smokeUser = "openpiso-smoke"
$smokeUserCreated = $false
$lockJob = $null
$repoRoot = Resolve-Path (Join-Path $PSScriptRoot "..\..")
$updateLeg = [bool]($UpdateKey -and $OlderClientDir)
$payloadRoot = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { $env:TEMP }
$payloadDir = Join-Path $payloadRoot "openpiso-client-payload"

$checks = New-Object System.Collections.ArrayList
$failed = $false
$clientLaunchedBy = $null
$pending = $null
$installers = @{}
$updateReport = $null

# Records a check and prints it; a failure stops the remaining checks.
function Add-Check([string]$Name, [bool]$Ok, [string]$Detail) {
    [void]$script:checks.Add([ordered]@{ name = $Name; ok = $Ok; detail = $Detail })
    if ($Ok) { Write-Host "PASS ${Name}: $Detail" } else { Write-Host "FAIL ${Name}: $Detail" }
    if (-not $Ok) {
        $script:failed = $true
        throw "Stopping after failed check '$Name'"
    }
}

# Polls $Condition until it returns something truthy (which is returned) or
# the timeout passes (returns $null). Errors count as "not yet".
function Wait-Until([scriptblock]$Condition, [int]$TimeoutSeconds, [int]$IntervalSeconds) {
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ($true) {
        try {
            $result = & $Condition
            if ($result) { return $result }
        } catch {}
        if ((Get-Date) -ge $deadline) { return $null }
        Start-Sleep -Seconds $IntervalSeconds
    }
}

function Find-InstallerIn([string]$Dir) {
    $found = @(Get-ChildItem -Path $Dir -Filter "*-setup.exe" -File -ErrorAction SilentlyContinue)
    if ($found.Count -ne 1) {
        throw "Expected exactly one *-setup.exe in $Dir, found $($found.Count)"
    }
    return $found[0]
}

function Find-Installer([string]$SubDir) {
    return Find-InstallerIn (Join-Path $InstallerDir $SubDir)
}

function Get-GuardProcessId {
    (Get-CimInstance Win32_Service -Filter "Name='$guardService'").ProcessId
}

# LogonUser for the standard-user probes; the token is impersonated in-process.
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
namespace OpenPisoSmoke {
    public static class Logon {
        [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        public static extern bool LogonUser(string user, string domain, string password, int logonType, int provider, out IntPtr token);
    }
}
"@

# As the standard user $UserName (an interactive logon token, impersonated),
# tries every way to put bytes into the staging folder: create a file, create
# or open the `client-up` marker, create a folder, and modify, delete or rename
# each file already there. Also tries to create a folder in the install
# directory, which is how a user would pre-plant the staging folder itself.
# Returns the attempts; a `control` write into $ControlDir proves the token works.
function Test-StandardUserWrites([string]$UserName, [string]$Password, [string]$ControlDir, [string]$Tag) {
    # Interactive logon (2) where the account may log on locally, as on a
    # shop PC; network logon (3) otherwise. Both carry the Users group.
    $token = [IntPtr]::Zero
    $logonType = 2
    if (-not [OpenPisoSmoke.Logon]::LogonUser($UserName, ".", $Password, $logonType, 0, [ref]$token)) {
        $logonType = 3
        if (-not [OpenPisoSmoke.Logon]::LogonUser($UserName, ".", $Password, $logonType, 0, [ref]$token)) {
            throw "LogonUser($UserName) failed with Win32 error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())"
        }
    }
    $identity = [Security.Principal.WindowsIdentity]::new($token)
    $probe = [ordered]@{
        user = $identity.Name
        logon_type = $logonType
        is_admin = [bool]($identity.Groups | Where-Object { $_.Value -eq "S-1-5-32-544" })
    }
    $attempts = New-Object System.Collections.ArrayList
    [void]$attempts.Add([ordered]@{ name = "control"; kind = "write"; path = (Join-Path $ControlDir "$Tag.txt"); expect = "allowed" })
    [void]$attempts.Add([ordered]@{ name = "create_file"; kind = "write"; path = (Join-Path $stagingDir "probe-$Tag.txt"); expect = "denied" })
    [void]$attempts.Add([ordered]@{ name = "create_marker"; kind = "open"; path = (Join-Path $stagingDir "client-up"); expect = "denied" })
    [void]$attempts.Add([ordered]@{ name = "create_folder"; kind = "mkdir"; path = (Join-Path $stagingDir "probe-$Tag"); expect = "denied" })
    [void]$attempts.Add([ordered]@{ name = "preplant_staging_folder"; kind = "mkdir"; path = (Join-Path $installDir "update-probe-$Tag"); expect = "denied" })
    foreach ($file in @(Get-ChildItem -Path $stagingDir -File | ForEach-Object FullName)) {
        foreach ($kind in @("open", "delete", "rename")) {
            [void]$attempts.Add([ordered]@{ name = "$kind $(Split-Path $file -Leaf)"; kind = $kind; path = $file; expect = "denied" })
        }
    }
    try {
        [Security.Principal.WindowsIdentity]::RunImpersonated($identity.AccessToken, [Action]{
                foreach ($attempt in $attempts) {
                    try {
                        switch ($attempt.kind) {
                            "write" { [IO.File]::WriteAllText($attempt.path, "standard user probe") }
                            "open" { [IO.File]::Open($attempt.path, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::Write).Dispose() }
                            "mkdir" { [void][IO.Directory]::CreateDirectory($attempt.path) }
                            "delete" { [IO.File]::Delete($attempt.path) }
                            "rename" { [IO.File]::Move($attempt.path, "$($attempt.path).moved") }
                        }
                        $attempt.outcome = "allowed"
                    } catch {
                        $cause = $_.Exception.GetBaseException()
                        if ($cause -is [UnauthorizedAccessException]) { $attempt.outcome = "denied" } else { $attempt.outcome = "error: $($cause.Message)" }
                    }
                }
            }.GetNewClosure())
    } finally {
        $identity.Dispose()
    }
    $probe.attempts = $attempts
    return $probe
}

# Records the checks for one Test-StandardUserWrites run.
function Add-StandardUserChecks($Probe, [string]$Tag) {
    $control = $Probe.attempts | Where-Object { $_.name -eq "control" }
    Add-Check "standard_user_${Tag}_token" (-not $Probe.is_admin -and $control.outcome -eq "allowed") "$($Probe.user) (logon type $($Probe.logon_type)): admin $($Probe.is_admin), control write $($control.outcome)"
    $notDenied = @($Probe.attempts | Where-Object { $_.expect -eq "denied" -and $_.outcome -ne "denied" } | ForEach-Object { "$($_.name) -> $($_.outcome)" })
    $count = @($Probe.attempts | Where-Object { $_.expect -eq "denied" }).Count
    Add-Check "standard_user_${Tag}_denied" ($notDenied.Count -eq 0) "$count write attempts on $stagingDir; not denied: $($notDenied -join '; ')"
}

# Every Guard log line, oldest first, as text (the logs are JSON lines).
function Get-GuardLogLines {
    @(Get-ChildItem -Path $guardLogDir -Filter "client-guard.*.log" -File -ErrorAction SilentlyContinue |
        Sort-Object Name | ForEach-Object { Get-Content -Path $_.FullName })
}

# Guard log lines after the first $Skip that match $Pattern.
function Get-GuardLogMatches([int]$Skip, [string]$Pattern) {
    @(Get-GuardLogLines | Select-Object -Skip $Skip | Where-Object { $_ -match $Pattern })
}

# Rewrites the Guard's attempt record (JSON, no BOM: the Guard reads a record
# it cannot parse as no record at all).
function Set-AttemptRecord([string]$Path, $Record) {
    [IO.File]::WriteAllText($Path, ($Record | ConvertTo-Json -Compress), [Text.UTF8Encoding]::new($false))
}

# Offers $Installer and $Signature as the Admin's Client payload. The Admin
# names a version only once the signature exists, so it is written last.
function Set-Payload([string]$Installer, [string]$Signature) {
    Copy-Item -Path $Installer -Destination (Join-Path $payloadDir "client-setup.exe") -Force
    Copy-Item -Path $Signature -Destination (Join-Path $payloadDir "client-setup.exe.sig") -Force
}

# Withdraws the payload, signature first, so the Admin names no version.
function Clear-Payload {
    Remove-Item -Path (Join-Path $payloadDir "client-setup.exe.sig") -Force -ErrorAction SilentlyContinue
    Remove-Item -Path (Join-Path $payloadDir "client-setup.exe") -Force -ErrorAction SilentlyContinue
}

# Starts a fresh Guard and Client: the Guard's in-memory hold after a failed
# Client Update is gone, and the new Client's zero-time shutdown grace starts
# over. Returns once the new Client has reported its endpoint to the new Guard.
function Restart-GuardAndClient([string]$Tag) {
    Stop-Service -Name $guardService -Force
    Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue | Stop-Process -Force
    $logStart = @(Get-GuardLogLines).Count
    Start-Service -Name $guardService
    $reported = Wait-Until {
        @(Get-GuardLogLines | Select-Object -Skip $logStart | Where-Object { $_ -match "Client reported its Admin endpoint" }).Count -ge 1
    } 120 2
    $clientUp = [bool](Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue)
    Add-Check "${Tag}_fresh_guard_and_client" ([bool]$reported -and $clientUp) "Guard restarted; Client running $clientUp; endpoint reported within 120 s $([bool]$reported)"
}

# Offers one bad payload to a fresh Guard and Client and watches the Guard
# reject it. The Client must keep the process it had, the Update Cover must
# never appear, and the failure must be logged with a reason matching $Reason.
# The failure must count as one attempt in the Guard's durable record, which
# is then removed so the next leg starts from none. With $CheckHold the
# payload stays offered for 25 s (more than two polls) after the failure, and
# the Guard must not download it again.
function Test-BadPayload([string]$Name, [string]$Installer, [string]$Signature, [string]$Reason, [bool]$CheckHold) {
    $attemptRecord = Join-Path $stagingDir "attempt.json"
    Remove-Item -Path $attemptRecord -Force -ErrorAction SilentlyContinue
    Restart-GuardAndClient $Name
    $clientIds = @(Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue | ForEach-Object Id | Sort-Object)
    $logStart = @(Get-GuardLogLines).Count
    Set-Payload $Installer $Signature
    $offeredAt = Get-Date
    $seenIds = @{}
    $coverSeen = $false
    $failure = $null
    $failedAt = $null
    $deadline = $offeredAt.AddSeconds(90)
    while ((Get-Date) -lt $deadline) {
        if (Get-Process -Name "openpiso-update-cover" -ErrorAction SilentlyContinue) { $coverSeen = $true }
        foreach ($id in @(Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue | ForEach-Object Id)) { $seenIds[$id] = $true }
        if (-not $failure) {
            $failure = @(Get-GuardLogLines | Select-Object -Skip $logStart | Where-Object { $_ -match "Client Update failed" }) | Select-Object -First 1
            if ($failure) { $failedAt = Get-Date }
        }
        if ($failure -and (-not $CheckHold -or (Get-Date) -ge $failedAt.AddSeconds(25))) { break }
        Start-Sleep -Milliseconds 500
    }
    $lines = @(Get-GuardLogLines | Select-Object -Skip $logStart | Where-Object { $_ -match "Client Update|Client exit accepted|Tamper Kill" })
    Clear-Payload
    $clientIdsAfter = @(Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue | ForEach-Object Id | Sort-Object)
    Set-Content -Path (Join-Path $OutDir "$Name-guard-log.txt") -Value $lines -Encoding UTF8
    $downloads = @($lines | Where-Object { $_ -match "Admin names a different version; downloading" }).Count
    $record = Get-Content -Path $attemptRecord -Raw -ErrorAction SilentlyContinue | ConvertFrom-Json
    Remove-Item -Path $attemptRecord -Force -ErrorAction SilentlyContinue
    $script:updateReport.bad_payloads[$Name] = [ordered]@{
        client_ids_before = $clientIds
        client_ids_seen = @($seenIds.Keys | Sort-Object)
        client_ids_after = $clientIdsAfter
        update_cover_seen = $coverSeen
        downloads = $downloads
        seconds_to_reject = if ($failedAt) { [math]::Round(($failedAt - $offeredAt).TotalSeconds, 1) } else { $null }
        failure = $failure
        attempt_record = $record
    }

    Add-Check "${Name}_rejected" ([bool]$failure -and $failure -match $Reason) "Guard log has 'Client Update failed' matching '$Reason' within 90 s: $failure"
    Add-Check "${Name}_client_kept_its_process" ($clientIds.Count -eq 1 -and $seenIds.Count -eq 1 -and $seenIds.ContainsKey($clientIds[0]) -and "$clientIdsAfter" -eq "$clientIds") "Client process ids before $clientIds, seen $($seenIds.Keys -join ','), after $clientIdsAfter"
    Add-Check "${Name}_no_update_cover" (-not $coverSeen) "no openpiso-update-cover process sampled"
    Add-Check "${Name}_attempt_counted" ($null -ne $record -and $record.attempts -eq 1) "attempt.json after the failure: $($record | ConvertTo-Json -Compress)"
    $touched = @($lines | Where-Object { $_ -match "signature verified|Update Cover started|stopping the Client|running the installer|Client exit accepted|Tamper Kill detected" })
    Add-Check "${Name}_client_never_touched" ($touched.Count -eq 0) "Guard log lines past the check: $($touched.Count)"
    if ($CheckHold) {
        Add-Check "${Name}_hold" ($downloads -eq 1) "$downloads download(s) while the payload stayed offered 25 s after the failure"
    }
}

try {
    $adminInstaller = Find-Installer "admin-web-admin"
    $clientInstaller = Find-Installer "client"
    $installers = [ordered]@{ admin = $adminInstaller.Name; client = $clientInstaller.Name }

    # 1. Admin installer (per user; its hook adds the firewall rules).
    $proc = Start-Process -FilePath $adminInstaller.FullName -ArgumentList "/S" -Wait -PassThru
    Add-Check "admin_installer_exit" ($proc.ExitCode -eq 0) "exit code $($proc.ExitCode)"
    Add-Check "admin_exe_installed" (Test-Path $adminExe) $adminExe

    # 2. Firewall rules. The hook only warns when netsh fails, so assert them here.
    foreach ($rule in @(
            @{ check = "firewall_device_api"; name = "OpenPiso device API"; protocol = "TCP" },
            @{ check = "firewall_discovery"; name = "OpenPiso discovery"; protocol = "UDP" })) {
        $filter = Get-NetFirewallRule -DisplayName $rule.name -ErrorAction SilentlyContinue |
            Where-Object { "$($_.Enabled)" -eq "True" -and "$($_.Direction)" -eq "Inbound" -and "$($_.Action)" -eq "Allow" } |
            Get-NetFirewallPortFilter
        $ports = @($filter | ForEach-Object { "$($_.Protocol) $($_.LocalPort)" })
        Add-Check $rule.check ($ports -contains "$($rule.protocol) 3210") "'$($rule.name)' enabled inbound allow filters: $($ports -join ', ')"
    }

    # 3. Admin serves an unconfigured Web Admin. For the Client Update leg the
    # Admin looks for its Client payload in an empty directory; the files appear
    # only when the leg starts, so nothing updates early.
    if ($updateLeg) {
        New-Item -ItemType Directory -Path $payloadDir -Force | Out-Null
        $env:OPENPISO_CLIENT_PAYLOAD_DIR = $payloadDir
    }
    Start-Process -FilePath $adminExe | Out-Null
    $session = Wait-Until { Invoke-RestMethod -Uri "$webAdmin/session" -UseBasicParsing -TimeoutSec 5 } 120 2
    Add-Check "web_admin_session" ($null -ne $session) "GET /web-admin/session within 120 s"
    Add-Check "web_admin_unconfigured" ($session.configured -eq $false) "configured = $($session.configured)"

    # 4. Client installer. Its hook can abort without a documented exit code,
    # so the files and the Guard service are checked too.
    $installFirst = $clientInstaller
    if ($updateLeg) { $installFirst = Find-InstallerIn $OlderClientDir }
    $installers["client_installed_first"] = $installFirst.Name
    $proc = Start-Process -FilePath $installFirst.FullName -ArgumentList "/S" -Wait -PassThru
    Add-Check "client_installer_exit" ($proc.ExitCode -eq 0) "exit code $($proc.ExitCode)"
    Add-Check "client_exe_installed" (Test-Path $clientExe) $clientExe
    $guard = Wait-Until {
        $svc = Get-Service -Name $guardService -ErrorAction SilentlyContinue
        if ($svc -and $svc.Status -eq "Running") { $svc }
    } 30 1
    Add-Check "guard_running" ($null -ne $guard) "$guardService Running within 30 s"

    # 5. The Guard launches the Client into the active console session; a CI
    # runner may have none, so fall back to starting it here.
    $clientProc = Wait-Until { Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue } 45 1
    if ($clientProc) {
        $clientLaunchedBy = "guard"
    } else {
        $clientLaunchedBy = "script"
        Start-Process -FilePath $clientExe | Out-Null
        if ($env:GITHUB_ACTIONS) {
            Write-Host "::warning::Guard did not launch the Client (no console session?); the smoke script started it directly"
        }
    }
    Write-Host "Client launched by: $clientLaunchedBy"

    # 6. Owner Session via first-run setup. The PIN stays in memory only.
    $pin = "{0:D8}" -f (Get-Random -Minimum 0 -Maximum 100000000)
    $body = @{ pin = $pin } | ConvertTo-Json -Compress
    try {
        $setup = Invoke-RestMethod -Method Post -Uri "$webAdmin/setup" -Body $body -ContentType "application/json" `
            -SessionVariable web -UseBasicParsing -TimeoutSec 10
        Add-Check "owner_setup" ($null -ne $setup.csrf_token) "POST /web-admin/setup"
    } catch {
        if ($failed) { throw }
        Add-Check "owner_setup" $false "POST /web-admin/setup: $($_.Exception.Message)"
    }

    # 7. The unknown Client's heartbeat (every 5 s) lists it as a Pending PC.
    # It reaches the Admin over loopback by default, or over this machine's
    # LAN address when Server Discovery answers first. Only the Client Update
    # leg approves it (step 8): a registered PC with no time is told to power off.
    $pending = Wait-Until {
        $list = Invoke-RestMethod -Uri "$webAdmin/pcs/pending" -WebSession $web -UseBasicParsing -TimeoutSec 5
        @($list | Where-Object { $_ }) | Select-Object -First 1
    } 120 3
    Add-Check "pending_pc_listed" ($null -ne $pending) "GET /web-admin/pcs/pending non-empty within 120 s"
    $expectedCode = ($pending.mac -replace ":", "").ToUpper()
    $expectedCode = $expectedCode.Substring([Math]::Max(0, $expectedCode.Length - 4))
    Add-Check "approval_code" ($pending.approval_code -ceq $expectedCode) "mac $($pending.mac) -> $($pending.approval_code), expected $expectedCode"
    $localIps = @("127.0.0.1") + @(Get-NetIPAddress -AddressFamily IPv4 | ForEach-Object { $_.IPAddress })
    Add-Check "pending_source_ip" ($localIps -contains $pending.source_ip) "source_ip $($pending.source_ip) is this machine"

    # 8. Client Update leg (ADR-0095).
    if ($updateLeg -and $clientLaunchedBy -ne "guard") {
        # Without a console session the Guard cannot start the Update Cover and
        # refuses the update before touching the Client. That is not a pass.
        Write-Host "::warning::Client Update leg skipped: the Guard could not launch the Client, so there is no console session for the Update Cover"
        [void]$checks.Add([ordered]@{ name = "client_update_skipped"; ok = $true; detail = "no console session (client launched by $clientLaunchedBy)" })
    } elseif ($updateLeg) {
        $updateEvidence = [ordered]@{ bad_payloads = [ordered]@{} }
        $script:updateReport = $updateEvidence
        $logBefore = @(Get-GuardLogLines).Count
        $guardHashBefore = (Get-FileHash -Path $guardExe -Algorithm SHA256).Hash
        $updateEvidence.guard_sha256_before = $guardHashBefore
        $updateEvidence.guard_status_before = "$((Get-Service -Name $guardService).Status)"
        $updateEvidence.client_running_before = [bool](Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue)
        Add-Check "update_guard_running_before" ($updateEvidence.guard_status_before -eq "Running") "$guardService is $($updateEvidence.guard_status_before)"
        Add-Check "update_client_running_before" $updateEvidence.client_running_before "openpiso-client is running"

        # The Guard polls for updates only once the Client has reported its Admin
        # endpoint, which needs a heartbeat the Admin accepts, so approve the PC.
        $approveBody = @{ mac = $pending.mac } | ConvertTo-Json -Compress
        $approveHeaders = @{ "X-CSRF-Token" = $setup.csrf_token; "Origin" = "http://127.0.0.1:8080" }
        try {
            $approved = Invoke-RestMethod -Method Post -Uri "$webAdmin/pcs/pending/approve" -Body $approveBody -ContentType "application/json" `
                -Headers $approveHeaders -WebSession $web -UseBasicParsing -TimeoutSec 10
            Add-Check "update_pc_approved" ($null -ne $approved.id) "POST /web-admin/pcs/pending/approve -> $($approved.id)"
        } catch {
            if ($failed) { throw }
            Add-Check "update_pc_approved" $false "POST /web-admin/pcs/pending/approve: $($_.Exception.Message)"
        }
        $endpointReported = Wait-Until {
            @(Get-GuardLogLines | Select-Object -Skip $logBefore | Where-Object { $_ -match "Client reported its Admin endpoint" }).Count -ge 1
        } 120 2
        Add-Check "update_endpoint_reported" ([bool]$endpointReported) "Guard log has 'Client reported its Admin endpoint' within 120 s"

        # A throwaway standard user (Users group only). The password stays in
        # memory and the account is deleted in `finally`.
        $alphabet = [char[]]((48..57) + (65..90) + (97..122))
        $smokePassword = "Op1!" + -join ($alphabet | Get-Random -Count 10)
        net user $smokeUser $smokePassword /add | Out-Null
        Add-Check "standard_user_created" ($LASTEXITCODE -eq 0) "net user $smokeUser /add exit $LASTEXITCODE"
        $script:smokeUserCreated = $true
        $controlDir = Join-Path $payloadRoot "openpiso-standard-user-control"
        New-Item -ItemType Directory -Path $controlDir -Force | Out-Null
        icacls $controlDir /grant "${smokeUser}:(OI)(CI)M" | Out-Null

        # Before the first update: the Guard has made the staging folder (it
        # writes the marker there on Client connect), and a standard user can
        # neither plant a file in it nor create it themselves.
        Add-Check "staging_dir_exists" (Test-Path $stagingDir -PathType Container) $stagingDir
        $updateEvidence.staging_acl_before = (Get-Acl -Path $stagingDir).Sddl
        $updateEvidence.standard_user_before = Test-StandardUserWrites $smokeUser $smokePassword $controlDir "before"
        Add-StandardUserChecks $updateEvidence.standard_user_before "before"

        # The current Client, signed with the throwaway key, prepared outside
        # the payload directory so the Admin offers nothing yet.
        $signingDir = Join-Path $payloadRoot "openpiso-client-signing"
        New-Item -ItemType Directory -Path $signingDir -Force | Out-Null
        $signedInstaller = Join-Path $signingDir "client-setup.exe"
        Copy-Item -Path $clientInstaller.FullName -Destination $signedInstaller -Force
        & bun --cwd (Join-Path $repoRoot "apps/client") tauri signer sign -f (Resolve-Path $UpdateKey) -p $UpdateKeyPassword $signedInstaller
        Add-Check "update_payload_signed" ($LASTEXITCODE -eq 0 -and (Test-Path "$signedInstaller.sig")) "$signedInstaller.sig"

        # Carried Client already on the PC (ADR-0095's skip rule): a release
        # that changed nothing in the Client carries an older Client installer,
        # and the Admin names that version. With the PC on 0.0.1 and the Admin
        # carrying that same 0.0.1 installer, signed, the PC list must not mark
        # the PC, and over 30 s (three 10 s polls) the Guard must make no update
        # attempt: no Client Update log line, no Update Cover, same Client.
        $carriedOlder = Join-Path $signingDir "carried-older-setup.exe"
        Copy-Item -Path (Find-InstallerIn $OlderClientDir).FullName -Destination $carriedOlder -Force
        & bun --cwd (Join-Path $repoRoot "apps/client") tauri signer sign -f (Resolve-Path $UpdateKey) -p $UpdateKeyPassword $carriedOlder
        Add-Check "carried_older_signed" ($LASTEXITCODE -eq 0 -and (Test-Path "$carriedOlder.sig")) "$carriedOlder.sig"
        $carriedLogStart = @(Get-GuardLogLines).Count
        $carriedIds = @(Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue | ForEach-Object Id | Sort-Object)
        Set-Payload $carriedOlder "$carriedOlder.sig"
        $carriedSeenIds = @{}
        $carriedCover = $false
        $carriedEnd = (Get-Date).AddSeconds(30)
        while ((Get-Date) -lt $carriedEnd) {
            if (Get-Process -Name "openpiso-update-cover" -ErrorAction SilentlyContinue) { $carriedCover = $true }
            foreach ($id in @(Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue | ForEach-Object Id)) { $carriedSeenIds[$id] = $true }
            Start-Sleep -Milliseconds 500
        }
        $carriedPc = (Invoke-RestMethod -Uri "$webAdmin/dashboard" -WebSession $web -UseBasicParsing -TimeoutSec 5).pcs |
            Where-Object { $_.id -eq $approved.id } | Select-Object -First 1
        Clear-Payload
        $carriedIdsAfter = @(Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue | ForEach-Object Id | Sort-Object)
        $carriedLines = @(Get-GuardLogLines | Select-Object -Skip $carriedLogStart | Where-Object { $_ -match "Client Update|Tamper Kill" })
        $updateEvidence.carried_older = [ordered]@{
            client_ids_before = $carriedIds
            client_ids_seen = @($carriedSeenIds.Keys | Sort-Object)
            client_ids_after = $carriedIdsAfter
            update_cover_seen = $carriedCover
            guard_log = $carriedLines
            pc = $carriedPc
        }
        Add-Check "carried_older_not_marked" ($carriedPc.client_version -eq "0.0.1" -and $carriedPc.client_version_differs -eq $false) "PC JSON: client_version $($carriedPc.client_version), differs $($carriedPc.client_version_differs)"
        Add-Check "carried_older_no_attempt" ($carriedLines.Count -eq 0) "Guard log lines matching 'Client Update|Tamper Kill' while 0.0.1 was carried: $($carriedLines -join ' / ')"
        Add-Check "carried_older_no_update_cover" (-not $carriedCover) "no openpiso-update-cover process sampled"
        Add-Check "carried_older_client_kept_its_process" ($carriedIds.Count -eq 1 -and $carriedSeenIds.Count -eq 1 -and $carriedSeenIds.ContainsKey($carriedIds[0]) -and "$carriedIdsAfter" -eq "$carriedIds") "Client process ids before $carriedIds, seen $($carriedSeenIds.Keys -join ','), after $carriedIdsAfter"

        # Bad payloads (#70). Each is the Admin's own version, so the Admin
        # offers it, and each must fail before the Client is touched.
        # Wrong key: a key made here, never the Guard's compiled-in one.
        $wrongKeyDir = Join-Path $signingDir "wrong-key"
        New-Item -ItemType Directory -Path $wrongKeyDir -Force | Out-Null
        $wrongKeyPassword = -join ($alphabet | Get-Random -Count 16)
        & bun --cwd (Join-Path $repoRoot "apps/client") tauri signer generate --ci -f -w (Join-Path $wrongKeyDir "wrong.key") -p $wrongKeyPassword | Out-Null
        $wrongKeyInstaller = Join-Path $wrongKeyDir "client-setup.exe"
        Copy-Item -Path $clientInstaller.FullName -Destination $wrongKeyInstaller -Force
        & bun --cwd (Join-Path $repoRoot "apps/client") tauri signer sign -f (Join-Path $wrongKeyDir "wrong.key") -p $wrongKeyPassword $wrongKeyInstaller
        Add-Check "bad_payload_wrong_key_signed" ($LASTEXITCODE -eq 0 -and (Test-Path "$wrongKeyInstaller.sig")) "$wrongKeyInstaller.sig"
        # Truncated: the first half of the signed installer (its version
        # resource sits near the start) with the genuine signature.
        $truncatedInstaller = Join-Path $signingDir "truncated-setup.exe"
        Copy-Item -Path $signedInstaller -Destination $truncatedInstaller -Force
        $stream = [IO.File]::Open($truncatedInstaller, [IO.FileMode]::Open)
        $stream.SetLength([math]::Floor($stream.Length / 2))
        $stream.Dispose()
        # Oversized: a 64 KiB signature file, over the Guard's 8 KiB limit.
        $oversizedSignature = Join-Path $signingDir "oversized.sig"
        [IO.File]::WriteAllText($oversizedSignature, "A" * 65536)
        New-Item -ItemType Directory -Path $OutDir -Force | Out-Null

        Test-BadPayload "bad_payload_wrong_key" $wrongKeyInstaller "$wrongKeyInstaller.sig" "signature does not verify" $true
        Test-BadPayload "bad_payload_truncated" $truncatedInstaller "$signedInstaller.sig" "signature does not verify" $false
        Test-BadPayload "bad_payload_oversized_signature" $signedInstaller $oversizedSignature "installer\.sig: response too large" $false

        # A fresh Guard and Client for the genuine update, so the failed
        # attempts' hold is gone and the zero-time shutdown grace starts over.
        Restart-GuardAndClient "update"
        $logBefore = @(Get-GuardLogLines).Count

        # PC Monitoring and Client Recovery Escalation at their strictest (the
        # 30 s minimum delay), so an update that looks like a lost Client is
        # caught (#74). Turned on only now, so the bad-payload restarts above
        # are not counted. The PIN stays in memory only.
        try {
            $monitoringBody = @{ enabled = $true; current_pin = $pin } | ConvertTo-Json -Compress
            $null = Invoke-RestMethod -Method Put -Uri "$webAdmin/pc-monitoring/enabled" -Body $monitoringBody -ContentType "application/json" `
                -Headers $approveHeaders -WebSession $web -UseBasicParsing -TimeoutSec 10
            $escalationBody = @{ enabled = $true; delay_secs = 30; current_pin = $pin } | ConvertTo-Json -Compress
            $escalation = Invoke-RestMethod -Method Put -Uri "$webAdmin/pc-monitoring/escalation" -Body $escalationBody -ContentType "application/json" `
                -Headers $approveHeaders -WebSession $web -UseBasicParsing -TimeoutSec 10
            Add-Check "update_monitoring_armed" ($escalation.enabled -eq $true -and $escalation.delay_secs -eq 30) "PC Monitoring on; escalation enabled = $($escalation.enabled), delay $($escalation.delay_secs) s"
        } catch {
            if ($failed) { throw }
            Add-Check "update_monitoring_armed" $false "PUT /web-admin/pc-monitoring/{enabled,escalation}: $($_.Exception.Message)"
        }

        # The Admin serves the current Client, signed with the throwaway key.
        $payloadInstaller = Join-Path $payloadDir "client-setup.exe"
        Set-Payload $signedInstaller "$signedInstaller.sig"
        # The approved PC has no time, so its Client powers this machine off
        # once the Admin's shutdown grace (300 s by default) runs out. Both
        # halves of the leg share one deadline well before that; the finally
        # block then stops the Client.
        $deadline = (Get-Date).AddMinutes(3)

        # Named, then withdrawn before the Client is stopped (#68). Once the
        # Guard has both files it starts the Update Cover and asks the Admin
        # once more; taking the signature away in that window makes the Admin
        # name nothing. The Guard must stand down: the same Client keeps
        # running, the cover closes, and no attempt is recorded. No hold
        # starts either: the upgrade below runs on a later poll, not 10 minutes on.
        $signaturePath = "$payloadInstaller.sig"
        $attemptRecord = Join-Path $stagingDir "attempt.json"
        $clientPidsBefore = @(Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue | ForEach-Object { $_.Id } | Sort-Object)
        $downloaded = $false
        while (-not $downloaded -and (Get-Date) -lt $deadline) {
            $downloaded = [bool](Get-GuardLogLines | Select-Object -Skip $logBefore | Where-Object { $_ -match "downloaded installer and signature" })
            if (-not $downloaded) { Start-Sleep -Milliseconds 100 }
        }
        Move-Item -Path $signaturePath -Destination "$signaturePath.withdrawn" -Force
        Add-Check "standdown_payload_downloaded" $downloaded "Guard log has 'downloaded installer and signature'; signature then withdrawn"
        $stoodDown = Wait-Until {
            @(Get-GuardLogLines | Select-Object -Skip $logBefore | Where-Object { $_ -match "standing down" }).Count -ge 1
        } 30 1
        $coverClosed = Wait-Until { -not (Get-Process -Name "openpiso-update-cover" -ErrorAction SilentlyContinue) } 10 1
        $standDownLines = @(Get-GuardLogLines | Select-Object -Skip $logBefore)
        $clientPidsAfter = @(Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue | ForEach-Object { $_.Id } | Sort-Object)
        $updateEvidence.standdown_client_pids = "$($clientPidsBefore -join ',') -> $($clientPidsAfter -join ',')"
        Add-Check "standdown_logged" ([bool]$stoodDown) "Guard log has 'standing down' within 30 s of the withdrawal"
        Add-Check "standdown_client_never_stopped" (-not ($standDownLines | Where-Object { $_ -match "stopping the Client|running the installer" })) "no 'stopping the Client' or 'running the installer' in the Guard log"
        Add-Check "standdown_same_client" ($clientPidsBefore.Count -ge 1 -and "$clientPidsBefore" -eq "$clientPidsAfter") "openpiso-client pids $($updateEvidence.standdown_client_pids)"
        Add-Check "standdown_cover_closed" ([bool]$coverClosed) "no openpiso-update-cover process within 10 s of the stand-down"
        Add-Check "standdown_no_attempt_record" (-not (Test-Path $attemptRecord)) "$attemptRecord absent"

        # Forced abort (#67). Holding the Guard's image open without delete
        # sharing stops the installer from moving it aside, so the installer
        # aborts after the Guard has already stopped the Client. The Guard must
        # report the failure, never stop, keep its binary, relaunch the Client
        # and let the cover close.
        $abortLogBefore = @(Get-GuardLogLines).Count
        $guardPidBefore = Get-GuardProcessId
        $guardImageLock = [IO.File]::Open($guardExe, "Open", "Read", "Read")
        try {
            Move-Item -Path "$signaturePath.withdrawn" -Destination $signaturePath -Force
            $abortFailure = Wait-Until {
                Get-GuardLogLines | Select-Object -Skip $abortLogBefore |
                    Where-Object { $_ -match "Client Update failed" -and $_ -match "installer exited" } | Select-Object -First 1
            } 90 1
            Move-Item -Path $signaturePath -Destination "$signaturePath.withdrawn" -Force
        } finally {
            $guardImageLock.Close()
        }
        $abortClient = Wait-Until { Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue } 60 1
        $abortCoverClosed = Wait-Until { -not (Get-Process -Name "openpiso-update-cover" -ErrorAction SilentlyContinue) } 30 1
        New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
        Set-Content -Path (Join-Path $OutDir "client-update-abort-guard-log.txt") -Encoding UTF8 `
            -Value @(Get-GuardLogLines | Select-Object -Skip $abortLogBefore | Where-Object { $_ -match "Client Update|Client Guard starting|Client liveness|Tamper Kill" })
        $updateEvidence.abort_failure = "$abortFailure"
        Add-Check "abort_reported" ($null -ne $abortFailure) "Guard logged the installer's failure: $abortFailure"
        Add-Check "abort_guard_never_stopped" ((Get-GuardProcessId) -eq $guardPidBefore -and "$((Get-Service -Name $guardService).Status)" -eq "Running") "$guardService still Running as pid $guardPidBefore"
        Add-Check "abort_guard_unchanged" ((Get-FileHash -Path $guardExe -Algorithm SHA256).Hash -eq $guardHashBefore) "client-guard.exe hash unchanged"
        Add-Check "abort_client_relaunched" ($null -ne $abortClient) "openpiso-client running again within 60 s"
        Add-Check "abort_cover_closed" ($null -ne $abortCoverClosed) "openpiso-update-cover gone within 30 s"

        # The Guard holds a failed version back, on disk and in memory; clear
        # both so the upgrade can follow at once. A running Client does not
        # reconnect to a restarted Guard, so end it while the Guard is stopped
        # (no Tamper Kill) and let the new Guard relaunch it.
        Stop-Service -Name $guardService
        Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue | Stop-Process -Force
        Remove-Item -Path $attemptRecord -Force -ErrorAction SilentlyContinue
        $logBefore = @(Get-GuardLogLines).Count
        Start-Service -Name $guardService
        $endpointAgain = Wait-Until {
            @(Get-GuardLogLines | Select-Object -Skip $logBefore | Where-Object { $_ -match "Client reported its Admin endpoint" }).Count -ge 1
        } 90 2
        Add-Check "abort_reset" ([bool]$endpointAgain) "Guard restarted and the relaunched Client reported its endpoint"
        $logBefore = @(Get-GuardLogLines).Count
        # The Client was just relaunched, so its shutdown grace starts again.
        $deadline = (Get-Date).AddMinutes(3)

        Move-Item -Path "$signaturePath.withdrawn" -Destination $signaturePath -Force
        $triggeredAt = Get-Date

        # Sample until the Guard binary has changed, the Guard and Client are
        # back, and the cover (if it was ever seen) is gone.
        $timeline = New-Object System.Collections.ArrayList
        $coverSeen = $false
        $coverWithGuardDown = $false
        $guardDownSeen = $false
        $installerPaths = @{}
        $coverPaths = @{}
        $finished = $false
        while ((Get-Date) -lt $deadline) {
            $guardStatus = "$((Get-Service -Name $guardService -ErrorAction SilentlyContinue).Status)"
            $coverProcs = @(Get-Process -Name "openpiso-update-cover" -ErrorAction SilentlyContinue)
            $installerProcs = @(Get-Process -Name "openpiso-client-update-setup" -ErrorAction SilentlyContinue)
            $cover = $coverProcs.Count -gt 0
            $installerRunning = $installerProcs.Count -gt 0
            foreach ($proc in $coverProcs) { if ($proc.Path) { $coverPaths[$proc.Path] = $true } }
            foreach ($proc in $installerProcs) { if ($proc.Path) { $installerPaths[$proc.Path] = $true } }
            $clientUp = [bool](Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue)
            [void]$timeline.Add([pscustomobject]@{
                seconds = [math]::Round(((Get-Date) - $triggeredAt).TotalSeconds, 1)
                guard = $guardStatus; cover = $cover; installer = $installerRunning; client = $clientUp
            })
            if ($cover) { $coverSeen = $true }
            if ($guardStatus -ne "Running") {
                $guardDownSeen = $true
                if ($cover) { $coverWithGuardDown = $true }
            }
            $replaced = (Test-Path $guardExe) -and ((Get-FileHash -Path $guardExe -Algorithm SHA256 -ErrorAction SilentlyContinue).Hash -ne $guardHashBefore)
            if ($replaced -and $guardStatus -eq "Running" -and $clientUp -and $coverSeen -and -not $cover) { $finished = $true; break }
            Start-Sleep -Milliseconds 250
        }
        New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
        $timeline | Export-Csv -Path (Join-Path $OutDir "client-update-timeline.csv") -NoTypeInformation
        # The cover is continuous: every sample from the first with the Client
        # gone up to the next with it back shows the cover.
        $goneAt = $null
        $backAt = $null
        for ($i = 0; $i -lt $timeline.Count; $i++) {
            if ($null -eq $goneAt) {
                if (-not $timeline[$i].client) { $goneAt = $i }
            } elseif ($timeline[$i].client) {
                $backAt = $i
                break
            }
        }
        $uncovered = @()
        if ($null -ne $goneAt -and $null -ne $backAt) {
            $uncovered = @($timeline[$goneAt..($backAt - 1)] | Where-Object { -not $_.cover } | ForEach-Object { $_.seconds })
        }
        $updateEvidence.uncovered_seconds = $uncovered
        $guardLog = @(Get-GuardLogLines)
        $newLog = @($guardLog | Select-Object -Skip $logBefore)
        $updateLines = @($newLog | Where-Object { $_ -match "Client Update|Client Guard starting|Client liveness|Client exit accepted|Tamper Kill" })
        # Always written, even when empty, so the artifact never lacks the file.
        Set-Content -Path (Join-Path $OutDir "client-update-guard-log.txt") -Value $updateLines -Encoding UTF8
        if (-not $finished) {
            # Unfiltered tail, so a timed-out leg explains itself.
            Set-Content -Path (Join-Path $OutDir "client-update-guard-log-full.txt") -Value @($newLog | Select-Object -Last 80) -Encoding UTF8
        }
        $updateEvidence.guard_sha256_after = (Get-FileHash -Path $guardExe -Algorithm SHA256).Hash
        $updateEvidence.guard_status_after = "$((Get-Service -Name $guardService).Status)"
        $updateEvidence.client_running_after = [bool](Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue)
        $updateEvidence.update_cover_seen = $coverSeen
        $updateEvidence.guard_stop_observed = $guardDownSeen
        $updateEvidence.cover_up_while_guard_down = $coverWithGuardDown
        $updateEvidence.seconds_to_finish = [math]::Round(((Get-Date) - $triggeredAt).TotalSeconds, 1)
        $stagedInstaller = Join-Path $stagingDir "openpiso-client-update-setup.exe"
        $stagedCover = Join-Path $stagingDir "openpiso-update-cover.exe"
        $updateEvidence.installer_paths = @($installerPaths.Keys)
        $updateEvidence.cover_paths = @($coverPaths.Keys)
        $updateEvidence.payload_sha256 = (Get-FileHash -Path $payloadInstaller -Algorithm SHA256).Hash
        $updateEvidence.staged_installer_sha256 = (Get-FileHash -Path $stagedInstaller -Algorithm SHA256 -ErrorAction SilentlyContinue).Hash
        $updateEvidence.staging_acl_after = (Get-Acl -Path $stagingDir).Sddl

        Add-Check "update_cover_seen" $coverSeen "openpiso-update-cover process observed"
        Add-Check "update_cover_continuous" ($null -ne $goneAt -and $null -ne $backAt -and $uncovered.Count -eq 0) "Client gone at sample $goneAt, back at sample $backAt; samples without the cover in between at seconds: $($uncovered -join ', ')"
        if ($guardDownSeen) {
            Add-Check "update_cover_survived_guard_stop" $coverWithGuardDown "cover running in a sample where the Guard service was not Running"
        }
        Add-Check "update_guard_replaced" ($updateEvidence.guard_sha256_after -ne $guardHashBefore) "client-guard.exe hash changed"
        Add-Check "update_guard_running_after" ($updateEvidence.guard_status_after -eq "Running") "$guardService is $($updateEvidence.guard_status_after)"
        Add-Check "update_client_running_after" $updateEvidence.client_running_after "openpiso-client is running"
        Add-Check "update_cover_closed" $finished "cover gone after the new Client is up (finished within 3 min: $finished)"
        foreach ($stage in @("Admin names a different version", "signature verified", "Update Cover started", "stopping the Client", "running the installer", "Client exit accepted")) {
            Add-Check "update_log_$($stage -replace '[^A-Za-z]+', '_')" ([bool]($updateLines | Where-Object { $_ -match [regex]::Escape($stage) })) "Guard log has '$stage'"
        }
        Add-Check "update_no_tamper_kill" (-not ($updateLines | Where-Object { $_ -match "Tamper Kill detected" })) "no Tamper Kill in the Guard log during the update"
        Add-Check "update_new_guard_started" (@($updateLines | Where-Object { $_ -match "Client Guard starting" }).Count -ge 1) "a Guard started after the installer ran"

        # Time without a Client (#74): the old Guard stopping it to the new
        # Client connecting to the new Guard, from the Guard's own timestamps.
        $events = @($newLog | ForEach-Object { try { $_ | ConvertFrom-Json } catch { $null } } | Where-Object { $_ })
        $stoppedAt = $events | Where-Object { $_.message -eq "Client Update: stopping the Client" } | Select-Object -First 1
        $afterStop = @($events | Where-Object { $stoppedAt -and [datetime]$_.timestamp -gt [datetime]$stoppedAt.timestamp })
        $connectedAt = $afterStop | Where-Object { $_.message -eq "Client liveness established" } | Select-Object -First 1
        if ($connectedAt) {
            $updateEvidence.client_down_seconds = [math]::Round(([datetime]$connectedAt.timestamp - [datetime]$stoppedAt.timestamp).TotalSeconds, 1)
        }
        Add-Check "update_client_down_measured" ($null -ne $updateEvidence.client_down_seconds) "'stopping the Client' -> 'Client liveness established': $($updateEvidence.client_down_seconds) s"
        # The new Guard relaunches at once rather than on its 15 s level check.
        $relaunchMessages = @($afterStop | Where-Object { $_.message -match "relaunch" } | ForEach-Object { $_.message })
        Add-Check "update_relaunched_at_once" (($relaunchMessages -contains "Client Update: relaunching the Client at once") -and -not ($relaunchMessages -match "level check")) "relaunch lines after the stop: $($relaunchMessages -join '; ')"

        # The update raised no Client Reachability Mismatch and no Escalated
        # Power Off. Meaningful only while the Admin can ping this PC.
        try {
            $hostCheck = Invoke-RestMethod -Method Post -Uri "$webAdmin/pc-monitoring/check/$($approved.id)" -Headers $approveHeaders `
                -WebSession $web -UseBasicParsing -TimeoutSec 10
            $updateEvidence.host_reachability_after = "$($hostCheck.host_reachability.state)"
            Add-Check "update_host_reachable" ($updateEvidence.host_reachability_after -eq "reachable") "Host Reachability $($updateEvidence.host_reachability_after)"
            # Invoke-RestMethod hands back a JSON array as ONE object; piping it
            # through ForEach-Object unrolls it into strings. Without that,
            # -contains never matches and both checks below pass vacuously.
            $eventTypes = @(Invoke-RestMethod -Uri "$webAdmin/audit/event-types" -WebSession $web -UseBasicParsing -TimeoutSec 10 | ForEach-Object { $_ } | ForEach-Object { "$_" })
            $updateEvidence.audit_event_types = $eventTypes
            Add-Check "update_no_reachability_mismatch" (-not ($eventTypes -contains "pc_monitoring_incident_opened")) "audit event types: $($eventTypes -join ', ')"
            Add-Check "update_no_escalated_power_off" (-not ($eventTypes -contains "pc_escalated_power_off")) "no pc_escalated_power_off in the Audit Log"
        } catch {
            if ($failed) { throw }
            Add-Check "update_monitoring_read" $false "PC Monitoring check or audit read: $($_.Exception.Message)"
        }

        # The installer and cover ran from the staging folder, and the staged
        # installer is byte for byte the signed payload the Admin served.
        Add-Check "update_installer_ran_from_staging" ($installerPaths.Count -ge 1 -and @($installerPaths.Keys | Where-Object { $_ -ne $stagedInstaller }).Count -eq 0) "installer image(s): $($installerPaths.Keys -join ', ')"
        Add-Check "update_cover_ran_from_staging" ($coverPaths.Count -ge 1 -and @($coverPaths.Keys | Where-Object { $_ -ne $stagedCover }).Count -eq 0) "cover image(s): $($coverPaths.Keys -join ', ')"
        Add-Check "update_staged_installer_is_payload" ($updateEvidence.staged_installer_sha256 -eq $updateEvidence.payload_sha256) "staged $($updateEvidence.staged_installer_sha256), payload $($updateEvidence.payload_sha256)"

        # After the update every staged file exists; none can be touched.
        $updateEvidence.standard_user_after = Test-StandardUserWrites $smokeUser $smokePassword $controlDir "after"
        Add-StandardUserChecks $updateEvidence.standard_user_after "after"

        # Reaching the named version clears the attempt record, so this
        # success cannot hold back the next update to the same version.
        $recordCleared = Wait-Until { -not (Test-Path $attemptRecord) } 45 1
        Add-Check "update_attempt_record_cleared" ([bool]$recordCleared) "$attemptRecord gone within 45 s of the update"
    }

    # 9. Locked downgrade leg (#69). The Client restarts at the start of each
    # half, which restarts its shutdown grace, so each half gets 3 minutes.
    if ($updateLeg -and $NewerClientDir -and $clientLaunchedBy -eq "guard") {
        $locked = [ordered]@{}
        $script:updateReport.locked_downgrade = $locked
        $adminVersion = (Invoke-RestMethod -Uri "http://127.0.0.1:3210/api/health" -UseBasicParsing -TimeoutSec 5).version
        $newerInstaller = Find-InstallerIn $NewerClientDir
        $newerVersion = [regex]::Match($newerInstaller.Name, '_(\d+\.\d+\.\d+)_').Groups[1].Value
        $locked.admin_version = $adminVersion
        $locked.newer_version = $newerVersion
        $pcId = $approved.id
        $getPc = {
            $dashboard = Invoke-RestMethod -Uri "$webAdmin/dashboard" -WebSession $web -UseBasicParsing -TimeoutSec 5
            $dashboard.pcs | Where-Object { $_.id -eq $pcId } | Select-Object -First 1
        }
        $logStart = @(Get-GuardLogLines).Count

        # Holds the Client executable open, read sharing only, from the moment
        # the Update Cover is up and the Client is gone until the installer has
        # come and gone (mechanism: ledger row 39).
        $lockFlag = Join-Path $payloadRoot "openpiso-client-lock.txt"
        Remove-Item -Path $lockFlag -Force -ErrorAction SilentlyContinue
        $script:lockJob = Start-Job -ArgumentList $clientExe, $lockFlag -ScriptBlock {
            param($exe, $flag)
            $end = (Get-Date).AddSeconds(170)
            while ((Get-Date) -lt $end) {
                if ((Get-Process openpiso-update-cover -ErrorAction SilentlyContinue) -and -not (Get-Process openpiso-client -ErrorAction SilentlyContinue)) {
                    $file = [IO.File]::Open($exe, 'Open', 'Read', 'Read')
                    Set-Content -Path $flag -Value "taken $(Get-Date -Format o)"
                    $seen = $false
                    $holdEnd = (Get-Date).AddSeconds(60)
                    while ((Get-Date) -lt $holdEnd) {
                        if (Get-Process openpiso-client-update-setup -ErrorAction SilentlyContinue) { $seen = $true } elseif ($seen) { break }
                        Start-Sleep -Milliseconds 200
                    }
                    $file.Close()
                    Add-Content -Path $flag -Value "released $(Get-Date -Format o) installer_seen=$seen"
                    return
                }
                Start-Sleep -Milliseconds 50
            }
        }

        # Install the newer Client by hand; its Guard is then named the Admin's
        # (older) version and downgrades. The record from the update above must
        # not hold it back.
        $proc = Start-Process -FilePath $newerInstaller.FullName -ArgumentList "/S" -Wait -PassThru
        Add-Check "locked_newer_installer_exit" ($proc.ExitCode -eq 0) "$($newerInstaller.Name) exit code $($proc.ExitCode)"
        # A manual install kills the running Client while the Guard watches,
        # which the Guard records as a Tamper Kill. That is main's behaviour for
        # any hand-run upgrade, not part of Client Update, so the Tamper Kill
        # check below starts after it.
        $logAfterManualInstall = @(Get-GuardLogLines).Count
        $guardHashNewer = (Get-FileHash -Path $guardExe -Algorithm SHA256).Hash
        $halfDeadline = (Get-Date).AddMinutes(3)
        $stale = $null
        while (-not $stale -and (Get-Date) -lt $halfDeadline) {
            $stale = Get-GuardLogMatches $logStart "still not on the named version" | Select-Object -First 1
            if (-not $stale) { Start-Sleep -Seconds 1 }
        }
        $staleAt = Get-Date
        $locked.lock_flag = @(Get-Content -Path $lockFlag -ErrorAction SilentlyContinue)
        Add-Check "locked_lock_taken" ([bool]($locked.lock_flag -match "^taken")) "openpiso-client.exe held: $($locked.lock_flag -join ' / ')"
        Add-Check "locked_downgrade_ran" ((Get-GuardLogMatches $logStart "running the installer").Count -ge 1) "the newer Guard ran the installer"
        Add-Check "locked_guard_replaced" ((Get-FileHash -Path $guardExe -Algorithm SHA256).Hash -ne $guardHashNewer) "client-guard.exe replaced by the Admin's version"
        Add-Check "locked_stale_client_logged" ([bool]$stale) "new Guard logs 'the Client is still not on the named version' within 3 min"
        $reported = Get-GuardLogMatches $logStart "Client reported its Admin endpoint" | Select-Object -Last 1
        Add-Check "locked_client_still_newer" ($reported -match [regex]::Escape($newerVersion)) "last endpoint report carries $newerVersion"

        # No retry inside the hold, while the failure is on the PC list.
        $coversBefore = (Get-GuardLogMatches $logStart "Update Cover started").Count
        Start-Sleep -Seconds 40
        $locked.covers_in_hold = (Get-GuardLogMatches $logStart "Update Cover started").Count - $coversBefore
        Add-Check "locked_no_retry_in_hold" ($locked.covers_in_hold -eq 0) "no new 'Update Cover started' in $([math]::Round(((Get-Date) - $staleAt).TotalSeconds)) s after the stale-Client log"
        $record = Get-Content -Path $attemptRecord -Raw | ConvertFrom-Json
        $locked.record_after_failure = $record
        Add-Check "locked_attempt_recorded" ($record.named_version -eq $adminVersion -and $record.attempts -eq 1) "attempt.json: $($record | ConvertTo-Json -Compress)"
        $pc = & $getPc
        $locked.pc_after_failure = $pc
        Add-Check "locked_pc_marked_failed" ($pc.client_version -eq $newerVersion -and $pc.client_version_differs -and $pc.client_update_failed) "PC JSON: client_version $($pc.client_version), differs $($pc.client_version_differs), update failed $($pc.client_update_failed)"

        # At the attempt bound the Guard gives up, even with the hold past.
        $record.attempts = 3
        $record.unix_seconds = [int64]$record.unix_seconds - 660
        Set-AttemptRecord $attemptRecord $record
        $givenUp = Wait-Until { (Get-GuardLogMatches $logStart "giving up on this version").Count -ge 1 } 30 1
        Add-Check "locked_gives_up_at_bound" ([bool]$givenUp) "Guard logs 'giving up on this version' with attempts = 3 and the hold past"
        Start-Sleep -Seconds 12
        Add-Check "locked_no_attempt_after_giving_up" ((Get-GuardLogMatches $logStart "Update Cover started").Count -eq $coversBefore) "no new 'Update Cover started' after giving up"

        # Below the bound with the hold past (aged by the script, not waited
        # out), the next poll repairs the Client and clears the record.
        $record.attempts = 1
        Set-AttemptRecord $attemptRecord $record
        $halfDeadline = (Get-Date).AddMinutes(3)
        $repaired = $null
        while (-not $repaired -and (Get-Date) -lt $halfDeadline) {
            $repaired = Get-GuardLogMatches $logStart "Client reported its Admin endpoint" | Select-Object -Last 1 |
                Where-Object { $_ -match [regex]::Escape($adminVersion) }
            if (-not $repaired) { Start-Sleep -Seconds 1 }
        }
        Add-Check "locked_repair_ran" ((Get-GuardLogMatches $logStart "Update Cover started").Count -gt $coversBefore) "a later attempt started"
        Add-Check "locked_client_repaired" ([bool]$repaired) "the Client reports $adminVersion within 3 min"
        $recordCleared = Wait-Until { -not (Test-Path $attemptRecord) } 30 1
        Add-Check "locked_attempt_record_cleared" ([bool]$recordCleared) "$attemptRecord gone once the Client is on $adminVersion"
        $pc = Wait-Until { $p = & $getPc; if ($p.client_version -eq $adminVersion) { $p } } 30 2
        $locked.pc_after_repair = $pc
        Add-Check "locked_pc_mark_cleared" ($pc -and -not $pc.client_version_differs -and -not $pc.client_update_failed) "PC JSON: client_version $($pc.client_version), differs $($pc.client_version_differs), update failed $($pc.client_update_failed)"
        Add-Check "locked_guard_running_after" ("$((Get-Service -Name $guardService).Status)" -eq "Running") "$guardService is Running"
        Add-Check "locked_client_running_after" ([bool](Get-Process -Name "openpiso-client" -ErrorAction SilentlyContinue)) "openpiso-client is running"
        @(Get-GuardLogLines | Select-Object -Skip $logStart) | Set-Content -Path (Join-Path $OutDir "client-update-locked-guard-log.txt") -Encoding UTF8
        $lockedLines = @(Get-GuardLogLines | Select-Object -Skip $logAfterManualInstall)
        Add-Check "locked_no_tamper_kill" (-not ($lockedLines | Where-Object { $_ -match "Tamper Kill detected" })) "no Tamper Kill in the Guard log after the manual install (Guard-driven downgrade and repair)"
        New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
        Set-Content -Path (Join-Path $OutDir "client-update-locked-guard-log.txt") -Encoding UTF8 -Value @(
            $lockedLines | Where-Object { $_ -match "Client Update|Client Guard starting|Client liveness|Client exit accepted|Admin endpoint|Tamper Kill" })
    }
} catch {
    # A failed check already recorded itself; anything else is a script error.
    if (-not $failed) {
        $failed = $true
        [void]$checks.Add([ordered]@{ name = "script_error"; ok = $false; detail = $_.Exception.Message })
        Write-Host "FAIL script_error: $($_.Exception.Message)"
    }
} finally {
    if ($lockJob) { try { Stop-Job $lockJob; Remove-Job $lockJob -Force } catch {} }
    # Stop the Guard first, or it relaunches the Client every 15 s.
    try { sc.exe stop $guardService | Out-Null } catch {}
    try { sc.exe config $guardService start= disabled | Out-Null } catch {}
    Get-Process -Name "openpiso-client", "openpiso-admin", "openpiso-update-cover", "openpiso-client-update-setup" -ErrorAction SilentlyContinue |
        Stop-Process -Force -ErrorAction SilentlyContinue
    if ($smokeUserCreated) { try { net user $smokeUser /delete | Out-Null } catch {} }

    $report = [ordered]@{
        ok = -not $failed
        checks = $checks
        client_launched_by = $clientLaunchedBy
        pending_pc = $pending
        installers = $installers
        client_update = $updateReport
    }
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
    $report | ConvertTo-Json -Depth 7 | Set-Content -Path (Join-Path $OutDir "installer-smoke.json") -Encoding UTF8
}

if ($failed) { exit 1 }
exit 0
