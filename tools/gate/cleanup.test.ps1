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
function New-Fixture {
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
    foreach ($path in $absent, $worldScript, $journal, "$journal.ready", $fence, $exeKeep, $savesKeep) {
        Assert-GateTest (-not (Test-Path -LiteralPath $path)) "removed $path"
    }
}
function Retry-Fixture([bool]$blocked) {
    $state = @{}
    $refused = $false
    try { Enter-GateInstall } catch { $refused = $true }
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
function Wait-FixtureExit {
    for ($i = 0; $i -lt 100; $i++) {
        $children = [Diagnostics.Process]::GetProcessesByName($processName)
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

Initialize-GateJob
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
            if (args[0] == "late") {
                Start(typeof(Fixture).Assembly.Location, "delay " + args[1]);
                File.WriteAllText("waiting", "");
            } else {
                if (args[0] == "delay") Thread.Sleep(500);
                Start(Path.GetFullPath("bin\\" + args[1] + ".exe"), "");
                return;
            }
        } else File.WriteAllText("started", "");
        for (int i = 0; i < 300 && !File.Exists("done"); i++) Thread.Sleep(50);
        File.WriteAllText("exiting", "");
    }
}
'@
    New-Fixture
    [IO.File]::WriteAllText($GameExe, 'staged build')
    Assert-GateTest (Exit-GateInstall) 'success'
    Assert-Restored

    foreach ($part in 'slot', 'GameExe', 'settings', 'absent', 'worldScript') {
        New-Fixture
        $file = Get-Variable -Name $part -ValueOnly
        $lock = [IO.File]::Open($file, 'Open', 'ReadWrite', 'None')
        try {
            Assert-GateTest (-not (Exit-GateInstall)) "locked $part fails visibly"
            Assert-GateTest (Test-Path -LiteralPath $journal) "locked $part retains journal"
            Assert-GateTest (Test-Path -LiteralPath "$runDir\keep\settings.ini") 'settings backup retained'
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
    [IO.File]::WriteAllText("$runDir\keep\settings.ini", 'wrong')
    Assert-GateTest (-not (Exit-GateInstall)) 'changed backup rejected'
    Assert-GateTest ([IO.File]::ReadAllText($settings) -ceq 'test') 'bad backup never restored'
    Retry-Fixture $true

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
    Assert-GateTest (Test-Path $journal) 'recovery pending while other game runs'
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
