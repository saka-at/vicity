# Windows PowerShell 5.1, no install or Pester required. Load functions only:
# never execute the gate's entry point, preflight, launcher or reporter.
$ErrorActionPreference = 'Stop'
$tokens = $errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile((Join-Path $PSScriptRoot 'gate.ps1'), [ref]$tokens, [ref]$errors)
if ($errors) { throw ($errors -join "\n") }
foreach ($statement in $ast.EndBlock.Statements) {
    if ($statement -is [Management.Automation.Language.FunctionDefinitionAst]) {
        . ([scriptblock]::Create($statement.Extent.Text))
    }
}
function Add-Line($message) { $notes.Add($message) }
$script:passed = 0
function Assert-GateTest([bool]$pass, $what) {
    if (-not $pass) { throw "gate test failed: $what ($($notes -join ' | '))" }
    $script:passed++
}
function New-Fixture([switch]$BeforeStage) {
    $script:notes = New-Object Collections.Generic.List[string]
    $script:state = @{}
    $script:Install = Join-Path $root ([guid]::NewGuid().ToString())
    $script:Bin = Join-Path $Install 'bin'
    $script:GameExe = Join-Path $Bin "$processName.exe"
    $script:exeKeep = "$GameExe.gate-keep"
    $script:dataDir = Join-Path $Install "data\$TitleId"
    $script:saves = Join-Path $dataDir 'saves'
    $script:savesKeep = "$saves.gate-keep"
    $script:worldScript = Join-Path $Bin 'test.luau'
    $script:journal = Join-Path $Install '.gate-recovery.json'
    $script:fence = Join-Path $Install '.gate-active'
    $script:runDir = Join-Path $Install 'run'
    $script:settings = Join-Path $dataDir 'settings.ini'
    $script:absent = Join-Path $dataDir 'launcher-wrote.ini'
    $script:slot = Join-Path $saves 'slot'
    New-Item -ItemType Directory -Path $Bin, $saves, $runDir | Out-Null
    Copy-Item -LiteralPath $dummy $GameExe
    [IO.File]::WriteAllText($slot, 'player')
    [IO.File]::WriteAllText($settings, 'original')
    Enter-GateInstall
    if ($BeforeStage) { return }
    $Exe = $dummy
    $anyWorld = $false
    $savePreset = ''
    Install-GateFiles
    foreach ($path in $slot, $settings, $absent, $worldScript) { [IO.File]::WriteAllText($path, 'test') }
}
function Assert-Restored {
    Assert-GateTest ((Get-Sha256 $GameExe) -eq (Get-Sha256 $dummy)) 'build content'
    Assert-GateTest ([IO.File]::ReadAllText($slot) -ceq 'player') 'save content'
    Assert-GateTest ([IO.File]::ReadAllText($settings) -ceq 'original') 'settings content'
    foreach ($path in "$Install\.gate-lock", "$Install\.gate-settings-keep", $absent, $worldScript, $journal, "$journal.ready", $fence, $exeKeep, $savesKeep) {
        Assert-GateTest (-not (Test-Path -LiteralPath $path)) "removed $path"
    }
}
function Retry-Fixture([bool]$blocked, $reason = "") {
    $state = @{}
    $refused = $false
    try { Enter-GateInstall } catch {
        $refused = $true
        if ($reason) { Assert-GateTest ($_ -match $reason) "expected $reason, got $_" }
        if (-not $blocked) { throw }
    }
    finally { if ($state.Lock) { $state.Lock.Dispose() } }
    Assert-GateTest ($refused -eq $blocked) "recovery refused=$blocked"
}
function Wait-Fixture($file) {
    for ($i = 0; $i -lt 100; $i++) {
        if (Test-Path -LiteralPath $file) { return }
        Start-Sleep -Milliseconds 50
    }
    throw "fixture failed to signal $file"
}
function Wait-FixtureExit($name = $processName) {
    for ($i = 0; $i -lt 100; $i++) {
        $children = [Diagnostics.Process]::GetProcessesByName($name)
        if (-not $children.Count) { return }
        foreach ($child in $children) { $child.Dispose() }
        Start-Sleep -Milliseconds 50
    }
    throw 'fixture did not exit'
}
function Stop-Fixture($child) {
    if (-not $child) { return }
    try {
        if (-not $child.HasExited) { $child.Kill() }
        if (-not $child.WaitForExit(5000)) { throw 'fixture did not exit' }
    } finally { $child.Dispose() }
}

function Start-FixtureGame($mode = 'now') {
    Start-GateLauncher $dummy "$mode $processName"
    $child = Wait-GateGame
    Assert-GateTest ($null -ne $child) 'find loop returned an owned game'
    Wait-Fixture "$Install\started"
    $child
}
function Test-GateExitRace([bool]$denied) {
    New-Fixture
    $child = Start-FixtureGame
    $child | Add-Member -Force ScriptMethod WaitForExit { param($ms) return $false }
    $state.Job | Add-Member -Force ScriptMethod Kill {
        param($handle)
        [IO.File]::WriteAllText("$Install\done", '')
        if ($denied) { throw 'exited concurrently' }
    }
    Close-GateGame $child $false $false 'fixture'
    Assert-GateTest (-not $state.Unknown -and [bool]($notes -match '^exit observed: ViCity')) 'exit proven'
    Assert-GateTest ([bool]($notes -match '^kill requested:') -and -not ($notes -match '^killed:')) 'natural exit wins'
    Assert-GateTest ((Complete-GateRun 2) -eq 2) 'report verdict kept'
    Assert-Restored
}

Initialize-GateJob
$LauncherTimeout = 5
$clock = [Diagnostics.Stopwatch]::StartNew()
Add-Type -TypeDefinition @'
using System.IO;
using System.Threading;
public class BriefLock {
    public static void Hold(string path) {
        var stream = File.Open(path, FileMode.Open, FileAccess.Read, FileShare.Read);
        ThreadPool.QueueUserWorkItem(delegate { Thread.Sleep(650); stream.Dispose(); });
    }
}
'@
$processName = "g22-gate-fixture-$([guid]::NewGuid().ToString('N'))"
$gameNames = @($processName)
$TitleId = '1234'
$root = Join-Path ([IO.Path]::GetTempPath()) "$processName tests"
$dummy = Join-Path $root "$processName-launch.exe"
$other = $null
New-Item -ItemType Directory -Path $root | Out-Null
try {
    # All descendants also have a bounded lifetime and a fixture-local
    # shutdown signal in case an assertion interrupts the test.
    Add-Type -OutputAssembly $dummy -OutputType ConsoleApplication -TypeDefinition @'
using System;
using System.IO;
using System.Diagnostics;
using System.Threading;
public class Fixture {
    static void Start(string image, string args) {
        Process.Start(new ProcessStartInfo(image, args) { UseShellExecute = false, CreateNoWindow = true }).Dispose();
    }
    public static void Main(string[] args) {
        if (args.Length != 0) {
            if (args[0] == "write-dump") {
                File.WriteAllText("dumping", "");
                Thread.Sleep(11000);
                File.WriteAllText("dumped", "");
                return;
            }
            if (args[0] == "orphan") {
                Start(typeof(Fixture).Assembly.Location, "");
                return;
            }
            if (args[0] == "detached") {
                Start(typeof(Fixture).Assembly.Location, "delay " + args[1]);
                return;
            }
            if (args[0] == "holder") {
                Start(typeof(Fixture).Assembly.Location, "");
            } else if (args[0] == "late") {
                Start(typeof(Fixture).Assembly.Location, "delay " + args[1]);
                File.WriteAllText("waiting", "");
            } else {
                if (args[0] == "delay") Thread.Sleep(500);
                string image = Path.GetFullPath("bin\\" + args[1] + ".exe");
                Start(image, "");
                if (args[0] == "dump") Start(image, "write-dump");
                return;
            }
        } else File.WriteAllText("started", "");
        for (int i = 0; i < 300 && !File.Exists("done"); i++) {
            if (File.Exists("relaunch") && !File.Exists("second")) {
                File.WriteAllText("second", "");
                Start(typeof(Fixture).Assembly.Location, "");
                return;
            }
            Thread.Sleep(50);
        }
        File.WriteAllText("exiting", "");
    }
}
'@
    New-Fixture
    $boot = Get-GateBoot
    Assert-GateTest ($boot -gt 0 -and $boot -eq (Get-GateBoot)) 'stable System creation time'
    Write-GateFence
    $state.Lock.Dispose()
    Retry-Fixture $true 'recorded gate still running'
    Assert-GateTest ((Test-Path $fence) -and [IO.File]::ReadAllText($slot) -eq 'test') 'same boot holds'
    & {
        function Get-GateBoot { $script:boot + 1 }
        Retry-Fixture $false
    }
    Assert-Restored

    Test-GateExitRace $true
    Test-GateExitRace $false

    New-Fixture
    $child = Start-FixtureGame 'detached'
    $child | Add-Member -Force ScriptMethod WaitForExit { param($ms) return $false }
    Close-GateGame $child $false $false 'fixture'
    Assert-GateTest ($notes -contains "killed: ViCity $($child.Id) had not ended 10 s after the close") 'reporter text'
    Assert-GateTest ((Complete-GateRun 0) -eq 0) 'pass kept'
    Assert-Restored

    New-Fixture
    $child = Start-FixtureGame
    [IO.File]::WriteAllText("$Install\relaunch", '')
    Assert-GateTest ($child.WaitForExit(5000)) 'first game exited'
    Close-GateGame $child $true $false 'fixture'
    Assert-GateTest (Exit-GateInstall) 'relaunch drained'
    Assert-GateTest ([bool]($notes -match '^killed: ViCity')) 'replacement found and stopped'
    Assert-Restored

    New-Fixture
    $child = Start-FixtureGame 'dump'
    Wait-Fixture "$Install\dumping"
    [IO.File]::WriteAllText("$Install\done", '')
    Assert-GateTest ($child.WaitForExit(5000)) 'game exits before writer'
    Assert-GateTest (Exit-GateInstall) 'writer given over ten seconds'
    Assert-GateTest ((Test-Path "$Install\dumped") -and -not ($notes -match '^kill requested:')) 'writer finished naturally'
    Assert-Restored

    New-Fixture
    [IO.File]::WriteAllText($GameExe, 'staged build')
    Assert-GateTest (Exit-GateInstall) 'success'
    Assert-Restored

    New-Fixture -BeforeStage
    $keep = Join-Path $Install '.gate-settings-keep'
    New-Item -ItemType Directory -Path $keep | Out-Null
    $foreign = Join-Path $keep 'player.txt'
    [IO.File]::WriteAllText($foreign, 'player file')
    Restore-Install -Retry
    Save-GateSettings
    Assert-GateTest (Exit-GateInstall) 'foreign file does not fail cleanup'
    Assert-GateTest ([IO.File]::ReadAllText($foreign) -ceq 'player file') 'foreign file preserved'
    Assert-GateTest (@($notes -eq "Left non-empty settings directory in place: $keep").Count -eq 1) 'one notice per run'
    Remove-Item -LiteralPath $foreign
    Retry-Fixture $false
    Assert-Restored

    New-Fixture -BeforeStage
    $Exe = $dummy
    $anyWorld = $false
    $savePreset = ''
    [BriefLock]::Hold($GameExe)
    Install-GateFiles
    Assert-GateTest ($state.Ready) 'stage retries a busy image'
    [BriefLock]::Hold($GameExe)
    Assert-GateTest (Exit-GateInstall) 'restore retries a busy image'
    Assert-Restored

    New-Fixture -BeforeStage
    Save-GateSettings
    New-Item -ItemType Directory -Path "$savesKeep.tmp" | Out-Null
    [IO.File]::WriteAllText("$exeKeep.tmp", 'partial')
    $state.Lock.Dispose()
    Retry-Fixture $false
    Assert-GateTest (-not (Test-Path "$exeKeep.tmp") -and -not (Test-Path "$savesKeep.tmp")) 'pre-ready partial copies removed'
    Assert-Restored

    New-Fixture
    $state.Lock.Dispose()
    Remove-Item -LiteralPath $runDir -Recurse
    # A new holder of the recorded PID has its own live child.
    $info = [Diagnostics.ProcessStartInfo]::new($dummy, 'holder')
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.WorkingDirectory = $Install
    $other = [Diagnostics.Process]::Start($info)
    Wait-Fixture "$Install\started"
    Write-GateRecord $fence "v2 $boot $($other.Id) $($other.StartTime.ToFileTimeUtc() - 1)"
    & {
        function Get-GateCreationTime($ownerId, $children) {
            $time = [VicityGate.Job]::CreationTime($ownerId, $children)
            if ($null -ne $children) { $children[0] = 0 }
            $time
        }
        Retry-Fixture $true 'cannot verify process creation time'
        Assert-GateTest ((Test-Path $fence) -and [IO.File]::ReadAllText($slot) -eq 'test') 'unreadable child time veto'
    }
    Retry-Fixture $false
    Assert-Restored
    Assert-GateTest (-not $other.HasExited -and -not (Test-Path "$Install\exiting")) 'new holder and child still live'
    [IO.File]::WriteAllText("$Install\done", '')
    Wait-FixtureExit "$processName-launch"
    $other.Dispose()
    $other = $null

    foreach ($older in $true, $false) {
        New-Fixture
        $state.Lock.Dispose()
        $info.Arguments = 'orphan'
        $info.WorkingDirectory = $Install
        $other = [Diagnostics.Process]::Start($info)
        $created = $other.StartTime.ToFileTimeUtc()
        Wait-Fixture "$Install\started"
        Assert-GateTest ($other.WaitForExit(5000)) 'fixture gate exited'
        # Simulate the same PID being assigned to a gate after the child started.
        if ($older) { $created = [DateTime]::UtcNow.ToFileTimeUtc() + 1 }
        Write-GateRecord $fence "v2 $boot $($other.Id) $created"
        $other.Dispose()
        $other = $null
        if ($older) {
            Retry-Fixture $false
            Assert-GateTest (-not (Test-Path "$Install\exiting")) 'older child still live'
        } else {
            Retry-Fixture $true 'possible gate child'
            Assert-GateTest ((Test-Path $fence) -and [IO.File]::ReadAllText($slot) -eq 'test') 'orphan launcher veto'
        }
        [IO.File]::WriteAllText("$Install\done", '')
        Wait-FixtureExit "$processName-launch"
        if (-not $older) { Retry-Fixture $false }
        Assert-Restored
    }

    New-Fixture
    $state.Lock.Dispose()
    # Same PID, different creation FILETIME simulates reuse after a gate crash.
    Write-GateRecord $fence "v2 $boot $PID 1"
    [BriefLock]::Hold($GameExe)
    Retry-Fixture $false
    Assert-Restored

    New-Fixture
    $state.Lock.Dispose()
    foreach ($file in $fence, $journal) {
        foreach ($bad in '', '{', ([string][char]0), '{}') {
            [IO.File]::WriteAllText($file, $bad)
            Retry-Fixture $true 'invalid .*If the gate refuses'
            Assert-GateTest ((Test-Path $file) -and [IO.File]::ReadAllText($slot) -eq 'test') 'bad record retained'
        }
        Remove-Item -LiteralPath $file
    }

    New-Fixture
    $child = Start-FixtureGame
    [IO.File]::WriteAllText("$Install\done", '')
    Assert-GateTest ($child.WaitForExit(5000)) 'exited before removal'
    [BriefLock]::Hold($fence)
    Assert-GateTest (Exit-GateInstall) 'fence removal retries'
    Assert-Restored

    New-Fixture
    & {
        function Get-GateCandidates($processName) {
            # No associated process, so Handle cannot be opened.
            [Diagnostics.Process]::new()
            [Diagnostics.Process]::GetProcessesByName($processName)
        }
        $child = Start-FixtureGame
        Assert-GateTest (-not $state.Unknown) 'unopenable candidate skipped'
        Assert-GateTest (Exit-GateInstall) 'other candidate stopped'
    }
    Assert-Restored

    New-Fixture
    $child = Start-FixtureGame
    $child | Add-Member -Force ScriptMethod WaitForExit { param($ms) return $false }
    $state.Job | Add-Member -Force ScriptMethod Kill { param($handle) }
    $timeout = $false
    try { Close-GateGame $child $false $true 'fixture' }
    catch { $timeout = $_ -match 'timeout waiting for ViCity' }
    Assert-GateTest ($timeout -and $state.Unknown) 'unobserved exit sets Unknown'
    Assert-GateTest ((Complete-GateRun 0) -eq 3 -and (Test-Path $fence)) 'cleanup overrides pass'
    [IO.File]::WriteAllText("$Install\done", '')
    Wait-FixtureExit

    foreach ($part in 'slot', 'GameExe', 'settings', 'absent', 'worldScript') {
        New-Fixture
        $file = Get-Variable -Name $part -ValueOnly
        $lock = [IO.File]::Open($file, 'Open', 'ReadWrite', 'None')
        try {
            Assert-GateTest (-not (Exit-GateInstall)) "locked $part fails visibly"
            Assert-GateTest (Test-Path -LiteralPath $journal) "locked $part retains journal"
            Assert-GateTest (Test-Path -LiteralPath "$Install\.gate-settings-keep\settings.ini") 'settings backup retained'
            if ($part -eq 'slot') { Assert-GateTest (Test-Path -LiteralPath $savesKeep) 'save retained' }
            if ($part -eq 'GameExe') { Assert-GateTest (Test-Path -LiteralPath $exeKeep) 'build retained' }
        } finally { $lock.Dispose() }
        Retry-Fixture $false
        Assert-Restored
    }

    New-Fixture
    Retry-Fixture $true
    $state.Lock.Dispose() # interruption before launch
    Retry-Fixture $false
    Assert-Restored

    New-Fixture
    [IO.File]::WriteAllText("$Install\.gate-settings-keep\settings.ini", 'wrong')
    Assert-GateTest (-not (Exit-GateInstall)) 'changed backup rejected'
    Assert-GateTest ([IO.File]::ReadAllText($settings) -ceq 'test') 'bad backup never restored'
    Retry-Fixture $true
    Retry-Fixture $true
    $left = @(Get-ChildItem -LiteralPath $Bin -Filter '*.gate-left-*')
    Assert-GateTest ($left.Count -eq 1 -and $left[0].Name -match '\.gate-left-\d{8}-\d{6}-\d{7}$') 'one timestamped exe per incident'

    New-Fixture
    Start-GateLauncher $dummy "now $processName"
    Wait-Fixture "$Install\started"
    Assert-GateTest ([VicityGate.Job]::Wait($state.Job.Launcher, 5000)) 'launcher exited'
    $state.Proc = Find-GateChild $state.Job $state.Image $processName
    Assert-GateTest ($null -ne $state.Proc) 'normal child found'
    [IO.File]::WriteAllText("$Install\done", '')
    Assert-GateTest ($state.Proc.WaitForExit(5000)) 'normal child exited'
    Assert-GateTest (Exit-GateInstall) 'clean job and recovery'
    Assert-GateTest (-not ($notes -match 'kill requested|killed:')) 'natural exit needs no kill'
    Assert-Restored

    New-Fixture
    $otherDir = Join-Path $root 'other'
    New-Item -ItemType Directory -Path $otherDir | Out-Null
    $otherExe = Join-Path $otherDir "$processName.exe"
    Copy-Item -LiteralPath $GameExe $otherExe
    Assert-GateTest ((Get-Sha256 $otherExe) -eq (Get-Sha256 $GameExe)) 'identical builds'
    $info = [Diagnostics.ProcessStartInfo]::new($otherExe)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.WorkingDirectory = $otherDir
    Start-GateLauncher $dummy "late $processName"
    $other = [Diagnostics.Process]::Start($info)
    Wait-Fixture "$otherDir\started"
    Wait-Fixture "$Install\waiting"
    Assert-GateTest (-not [VicityGate.Job]::Wait($state.Job.Launcher, 1)) 'launcher timeout'
    Assert-GateTest (-not (Exit-GateInstall)) 'foreign game defers recovery'
    Assert-GateTest ((Test-Path $journal) -and -not (Test-Path $fence)) 'foreign veto retains journal only'
    Assert-GateTest ([bool]($notes -match '^killed: ViCity .*kill confirmed')) 'late child confirmed'
    Assert-GateTest (-not $other.HasExited) 'other install untouched'
    Stop-Fixture $other
    $other = $null
    Retry-Fixture $false
    Assert-Restored

    New-Fixture
    $info.FileName = $GameExe
    $info.WorkingDirectory = $Install
    $other = [Diagnostics.Process]::Start($info)
    Wait-Fixture "$Install\started"
    $refused = $false
    try { Install-GateFiles } catch { $refused = $_ -match 'another game is running' }
    Assert-GateTest ($refused) 'foreign game vetoes staging'
    Assert-GateTest (-not (Exit-GateInstall)) 'foreign game blocks restore'
    Retry-Fixture $true
    Assert-GateTest (-not $other.HasExited -and [IO.File]::ReadAllText($slot) -eq 'test') 'foreign game and save untouched'
    Stop-Fixture $other
    $other = $null
    Retry-Fixture $false
    Assert-Restored

    foreach ($missing in 'journal', 'savesKeep', 'exeKeep') {
        New-Fixture
        $file = Get-Variable -Name $missing -ValueOnly
        Move-Item -LiteralPath $file "$file.lost"
        Assert-GateTest (-not (Exit-GateInstall)) "missing $missing fails closed"
        Assert-GateTest ([IO.File]::ReadAllText($slot) -ceq 'test') 'other files left in place'
        Retry-Fixture $true
        Move-Item -LiteralPath "$file.lost" $file
        Retry-Fixture $false
        Assert-Restored
    }

    New-Fixture
    Start-GateLauncher $dummy "now $processName"
    Wait-Fixture "$Install\started"
    $state.Image = [VicityGate.Job]::Canonical($otherExe)
    try { $null = Wait-GateGame } catch { }
    Assert-GateTest ($state.Unknown) 'find failure sets Unknown'
    Assert-GateTest (-not (Exit-GateInstall)) 'wrong canonical path quarantined'
    Assert-GateTest (-not ($notes -match '(kill requested|killed): ViCity')) 'ambiguous child left alone'
    Assert-GateTest ((Test-Path $journal) -and (Test-Path $fence)) 'ambiguity retains journal'
    [IO.File]::WriteAllText("$Install\done", '')
    Wait-Fixture "$Install\exiting"
    Wait-FixtureExit
    Retry-Fixture $true

    New-Fixture
    Start-GateLauncher $dummy "now $processName"
    Wait-Fixture "$Install\started"
    $state.Proc = Find-GateChild $state.Job $state.Image $processName
    Assert-GateTest ($null -ne $state.Proc) 'job member found'
    Assert-GateTest ([VicityGate.Job]::Wait($state.Job.Launcher, 5000)) 'launcher exited before denial'
    $state.Job | Add-Member -Force ScriptMethod Kill { param($handle) throw 'fixture access denied' }
    Assert-GateTest (-not (Exit-GateInstall)) 'denied kill fails cleanup'
    Assert-GateTest ([bool]($notes -match '^kill requested: ViCity') -and -not ($notes -match '^killed:')) 'no false kill'
    Assert-GateTest ((Test-Path $journal) -and (Test-Path $savesKeep) -and (Test-Path $fence)) 'unknown retains recovery'
    [IO.File]::WriteAllText("$Install\done", '')
    Wait-FixtureExit
    Retry-Fixture $true
    Assert-GateTest ([IO.File]::ReadAllText($slot) -ceq 'test') 'unknown blocks restoration'
    Write-Host "cleanup tests: $script:passed passed"
} finally {
    if ($other) { Stop-Fixture $other }
    if ($state.Lock) { $state.Lock.Dispose() }
    if ($state.Job) { $state.Job.Dispose() }
    if ($Install -and $Install.StartsWith("$root\")) { [IO.File]::WriteAllText("$Install\done", '') }
    for ($i = 0; $i -lt 170; $i++) {
        try { Remove-Item -LiteralPath $root -Recurse -Force; break }
        catch { if ($i -eq 169) { throw }; Start-Sleep -Milliseconds 100 }
    }
}
