# Windows PowerShell 5.1. Synthetic files only, no launcher or executable.
. "$PSScriptRoot\suite.ps1"
$passed=0
function Check($ok,$what) {
    if (!$ok) { throw "suite test failed $what" }
    $script:passed++
}
function Reject([scriptblock]$action,$pattern) {
    try { & $action | Out-Null } catch {
        if ("$_" -notmatch $pattern) { throw }
        $script:passed++
        return
    }
    throw "expected $pattern"
}
function Add-Line($message) { $notes.Add($message) }
# Extract the gate's actual polling loop, excluding all launch, ownership and
# shutdown statements. Substitute only the native memory/CPU counter provider.
class SuiteTestCounters {
    static [object] $Memory
    static [object] Read() { return [SuiteTestCounters]::Memory }
    static [double] Cpu([object]$handle) { return $handle.Elapsed.TotalSeconds }
}
$loops=@(foreach ($statement in $ast.EndBlock.Statements) {
    if ($statement -is [Management.Automation.Language.TryStatementAst]) {
        $statement.Body.Statements | Where-Object { $_ -is [Management.Automation.Language.WhileStatementAst] }
    }
})
if ($loops.Count -ne 1) { throw 'expected one top-level gate polling loop' }
$poll=[scriptblock]::Create($loops[0].Extent.Text.Replace('[VicityGate.Mem]','[SuiteTestCounters]'))

$model='0x6B13B6B43F959856'
$sample="sample x=0.000 y=0.000 z=0.000 yaw=0.00 speed=1.00 hour=12 minute=0 actor=vehicle driver=1 model=$model"
function Invoke-TestLoop($case) {
    $Bin=$runDir=Join-Path $tmp $case
    New-Item -ItemType Directory $Bin | Out-Null
    $worldScript="$Bin\watched.luau"; $liveFile="$Bin\input-live.txt"; $vise="$Bin\vise.log"
    if ($case -ne 'missing') { [IO.File]::WriteAllText("$Bin\vise_core.dll",'stub') }
    [IO.File]::WriteAllText($vise,"old log`n")
    [IO.File]::WriteAllText($liveFile,'')
    [SuiteTestCounters]::Memory=$null; $MemoryStopMB=100
    $id=if ($case -in 'append','retry','missed') { 'city' } else { 'low-flyover' }
    $path="$tmp\$id.scenario"
    $sc=Read-Scenario $path
    $suite=Get-SuiteRoute (Get-SuiteManifest $tmp) $tmp $path $sc $policy
    if ($case -eq 'missed') { $sc.Segments[0].Steps[1].T=29.9 }
    $suite.Boot=if ($case -eq 'cap') { 2 } else { 4 }
    $clock=@{Elapsed=@{TotalSeconds=0.0}}
    $proc=@{HasExited=$false;Handle=$clock}
    $Foreground=$NoPictures=$true; $MaxBackgroundCpuPercent=12
    $PlayDraws=1000; $PlayLines=2; $WorldTimeout=45; $BootTimeout=600
    $phase='boot'; $why=''; $ended=$firstFrame=$false; $segIndex=-1
    $seg=$pictureAt=$stallAt=$null; $routeId=''; $routeRan=$false; $held=@{}
    $run=$nextPress=$bootFrom=$nextMem=0
    $notes=New-Object Collections.Generic.List[string]
    $rejections=New-Object Collections.Generic.List[string]
    $ran=New-Object Collections.Generic.List[object]
    $cpuSamples=New-Object Collections.Generic.List[object]
    $fake=@{seq=0;retries=0;polls=0}
    function Measure-GateOutsideCpu($previous,$current) {
        if (!$fake.cpu) { $fake.cpu=$previous }
        return 0
    }
    function Add-Line($message) {
        $notes.Add($message)
        if ($case -eq 'partial' -and $message -like 'pad request * stick r 0 0') {
            [IO.File]::AppendAllText($liveFile,'broken')
        }
    }
    function Write-Reply($event) {
        $fake.seq++
        $tick=[int]($clock.Elapsed.TotalSeconds*1000)
        $line="S93 run=$($suite.Nonce) seq=$($fake.seq) tick_ms=$tick event=$event`n"
        [IO.File]::AppendAllText($vise,$line)
    }
    function Start-Sleep($Milliseconds) {
        if ($Milliseconds -eq 10) {
            $fake.retries++
            if ($case -eq 'retry') { $fake.padLock.Dispose() }
            return
        }
        if (++$fake.polls -gt 120) { throw "poll limit $case $phase" }
        $t=$clock.Elapsed.TotalSeconds
        $clock.Elapsed.TotalSeconds=switch ($phase) {
            boot { if (!$t) { 1 } else { $t+3 } }
            warmup { $phaseEnd }
            prepare { if ($case -eq 'late') { $phaseEnd } else { $t+1 } }
            guard { $t+0.5 }
            segment { $t+0.5 }
            drain { if ($case -eq 'timeout') { $phaseEnd+0.1 } else { $t+1 } }
            default { throw "unexpected phase $phase" }
        }
    }
    function Read-NewLines {
        if ($case -eq "device-$phase") { return 'host GPU device removed' }
        if ($phase -eq 'segment') {
            if ($case -eq 'quitTimed') { $proc.HasExited=$true; return }
            if ($case -eq 'memory') { [SuiteTestCounters]::Memory=@(5,0) }
        }
        if ($phase -eq 'boot') {
            # The second qualifying draw line coincides with a due press.
            $draws=if ($now -ge 7) { 1200 } else { 500 }
            return "t vicity_gpu::host: 60 fps, $draws draws/frame"
        }
        if ($phase -eq 'prepare') {
            if (!$fake.scriptLock) { $fake.scriptLock=[IO.File]::OpenRead($worldScript) }
            switch ($case) {
                'exit' { $proc.HasExited=$true; return }
                disappear { Remove-Item -LiteralPath $vise; return }
                rotate { [IO.File]::WriteAllText($vise,''); return }
                truncated { Write-Reply 'sample x=0.000 y=0.'; return }
                failure { Write-Reply 'failure actor lost'; return }
                nonce {
                    [IO.File]::AppendAllText($vise,"S93 run=old seq=1 tick_ms=1 event=motion_ready`n")
                    return
                }
            }
            if (!$suite.Stage) {
                Write-Reply 'setup'
                if ($suite.Setup.Count) { return }
            }
            if ($case -eq 'noEvidence') { Write-Reply 'world_done'; return }
            if ($case -eq 'collision') { Write-Reply 'world_done max_load_ms=20000'; return }
            Write-Reply 'world_done max_load_ms=19999'
            Write-Reply 'view_ready created_cam=1 camera=unknown'
            Write-Reply 'motion_ready'
            if ($case -eq 'duplicate') { $fake.seq--; Write-Reply 'motion_ready' }
            Write-Reply $sample
            if ($case -eq 'stall') { return 'vicity_gpu::stall: no frame begun for 30 s (stub)' }
        } elseif ($phase -eq 'guard' -or $phase -eq 'segment') {
            if ($case -eq 'stale') { return }
            if ($case -eq 'early') { Write-Reply 'release'; return }
            if ($phase -eq 'guard' -and $now -ge $suite.Ready+3) {
                # Log polling itself took 125 ms. Never timestamp at the deadline.
                $clock.Elapsed.TotalSeconds+=0.125
                if ($case -eq 'lateStart') { $clock.Elapsed.TotalSeconds+=0.375 }
                if ($case -in 'append','retry') { $fake.padLock=[IO.File]::OpenRead($liveFile) }
            }
            Write-Reply $sample
        } elseif ($phase -eq 'drain' -and $case -ne 'timeout') {
            Write-Reply 'release'
        }
    }
    try { . $poll } finally {
        if ($fake.padLock) { $fake.padLock.Dispose() }
        if ($fake.scriptLock) { $fake.scriptLock.Dispose() }
    }
    if ($case -eq 'vanished') { Remove-Item -LiteralPath $vise }
    Save-SuiteTrace $suite $runDir $why $rejections
    @{phase=$phase;why=$why;ended=$ended;notes=$notes;ran=$ran;cpu=$cpuSamples;fake=$fake
      suite=$suite;rejections=$rejections;step=$stepIndex}
}

$notes=New-Object Collections.Generic.List[string]
$tmp=Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $LaneFile="$tmp\lane.json"
    Reject { Read-SuiteLane $LaneFile } 'missing suite lane file'
    [IO.File]::WriteAllText($LaneFile,'{broken')
    Reject { Read-SuiteLane $LaneFile } 'unreadable suite lane file'
    $example=[IO.File]::ReadAllText("$Here\suite-lane.example.json").Replace('<LAB>',$tmp.Replace('\','\\'))
    [IO.File]::WriteAllText($LaneFile,$example.Replace('beside-exe','other'))
    Reject { Read-SuiteLane $LaneFile } 'replacement rule'
    [IO.File]::WriteAllText($LaneFile,($example -replace '[a-f0-9]{64}',''))
    Reject { Read-SuiteLane $LaneFile } 'invalid suite replacement SHA-256'
    [IO.File]::WriteAllText($LaneFile,$example.Replace('VICITY_ALIAS_SHARE','VICITY_SHADER_REPLACE'))
    Reject { Read-SuiteLane $LaneFile } 'invalid suite lane switch VICITY_SHADER_REPLACE'
    [IO.File]::WriteAllText($LaneFile,$example,[Text.Encoding]::Unicode)
    Reject { Read-SuiteLane $LaneFile } 'unreadable suite lane file'
    [IO.File]::WriteAllText($LaneFile,$example)
    $locked=[IO.File]::Open($LaneFile,'Open','Read','None')
    try { Reject { Read-SuiteLane $LaneFile } 'unreadable suite lane file' } finally { $locked.Dispose() }
    $policy=Read-SuiteLane $LaneFile
    Check ($policy.Sha -ceq (Get-Sha256 $LaneFile)) 'lane hashes original bytes'
    foreach ($side in 'A','B') {
        $folder="$tmp\$side\shader-replace"
        New-Item -ItemType Directory -Path "$folder\vignette" | Out-Null
        [IO.File]::WriteAllText("$folder\vignette\a",'')
        [IO.File]::WriteAllText("$folder\Z",'abc')
        Check ((Get-SuiteReplacementHash $folder) -ceq $policy.Replacement) 'example ordinal relative names and file bytes'
        [IO.File]::WriteAllText("$tmp\$side\vicity-engine.exe","$side Present did not plainly succeed")
    }
    New-Item -ItemType Directory -Path "$tmp\empty" | Out-Null
    Reject { Get-SuiteReplacementHash "$tmp\empty" } 'empty replacement folder'
    $junction="$tmp\link"
    New-Item -ItemType Junction -Path $junction -Target "$tmp\empty" | Out-Null
    try { Reject { Get-SuiteReplacementHash $junction } 'replacement link refused' }
    finally { [IO.Directory]::Delete($junction) }
    $src=$root93
    $m=Get-SuiteManifest $src
    $path="$src\sunset.scenario"
    $sc=Read-Scenario $path
    Reject { Get-SuiteRoute $m $src $path $sc $policy } 'unresolved'
    $sc.Name='s93-scout-probe'; $sc.Segments[0].Time=@(12,0)
    $r=Get-SuiteRoute $m $src $path $sc $policy
    Check $r.Scout 'local probe'
    $probe=([IO.File]::ReadAllText($path) -replace 'name s93-v1-sunset','name s93-scout-probe' -replace 'segment sunset 30','segment probe 30' -replace 'time \d+ \d+','time 12 0')
    [IO.File]::WriteAllText("$tmp\probe.scenario",$probe)
    $sc.Save='other'
    Reject { Get-SuiteRoute $m $src $path $sc $policy } 'preset differs'
    $root93=$tmp
    $m.boot_presses=4; $m.getters_confirmed=$true
    foreach ($entry in $m.scenes) {
        $id=$entry.id; $path="$tmp\$id.scenario"
        $draft=Get-Content -Raw -LiteralPath "$src\$id.scenario"
        $resolved=$draft -replace 'teleport <.+>','teleport 0 0 0 0' -replace '<recorded .+>','10 stick l 0 0' -replace '<lead-in-.+>','0 0 0' -replace '<beyond-end-.+>','0 1200 0'
        Set-Content -LiteralPath $path -Value $resolved -Encoding ascii
        $sc=Read-Scenario $path
        $entry.scenario_sha256=$sc.Sha
        $entry.pins=@(@(0,0,0),@(100,0,0),@(200,0,0),@(300,0,0))
        if ($entry.kind -eq 'on-foot') { $entry.pins=@(,(0,0,0))*4 }
        if ($entry.kind -eq 'drive') { $entry.door=@(0,0,0,90) }
        if ($entry.seat) { $entry.setup=@('0 press Y 100'); $entry.model=$model }
        $entry.heading_deg=90
        $entry.camera='test 0 0 60'
        $route=Get-SuiteRoute $m $tmp $path $sc $policy
        $lua=Get-SuiteLua $route $sc.Segments[0]
        Check ($lua -notmatch '@\w+@' -and !$route.Scout -and $lua.Contains($route.Nonce)) "render $id"
        if ($id -eq 'city') {
            Check ($lua.Contains('START_YAW = false, 90')) 'heading remains in degrees'
            foreach ($bad in '123','0x123', '0x6B13B6B43F95985Z') {
                $entry.model=$bad
                Reject { Get-SuiteRoute $m $tmp $path $sc $policy } 'driver setup'
            }
            $entry.model=$model
            $entry.pins[1]=@(0,0,0)
            Reject { Get-SuiteRoute $m $tmp $path $sc $policy } 'overlap'
            $entry.pins[1]=@(100,0,0)
            $entry.setup=@('1 trigger x 1')
            Reject { Get-SuiteRoute $m $tmp $path $sc $policy } 'neither'
            $entry.setup=@('0 press Y 100')
        }
    }
    $m | ConvertTo-Json -Depth 10 | Set-Content "$tmp\routes.json"
    $reporter="$tmp\stub.txt"
    Set-Content $reporter 'vicity-eligibility/2' -Encoding ascii
    $Job="$tmp\job"
    $cfg=[ordered]@{name='job';size='Smoke3';lane='warm';pairs=1;seed='a'*64;save='b'*64;reporter=Get-Sha256 $reporter
        a="$tmp\A\vicity-engine.exe";b="$tmp\B\vicity-engine.exe";cache="$tmp\seeded";repeat=$false;shot=$false}
    [IO.File]::WriteAllText($cfg.b,'old build')
    Reject { New-Matrix $cfg } 'cannot report Present outcome'
    [IO.File]::WriteAllText($cfg.b,'B Present did not plainly succeed')
    [IO.File]::WriteAllText("$tmp\B\shader-replace\Z",'def')
    Reject { New-Matrix $cfg } 'replacement digest differs'
    [IO.File]::WriteAllText("$tmp\B\shader-replace\Z",'abc')
    $plan=New-Matrix $cfg
    Check ($plan.lane_sha256 -ceq $policy.Sha -and $plan.replacement_sha256 -ceq $policy.Replacement) 'plan pins both digests'
    Check (($plan.rows.side -join '') -eq 'ABBAAB' -and $plan.rows.Count -eq 6) 'Smoke3 order'
    $cfg.size='Full7'
    $plan=New-Matrix $cfg
    Check ($plan.rows.Count -eq 14 -and $plan.rows[-1].id -eq 'water') 'Full7 order'
    $json=$plan | ConvertTo-Json -Depth 10
    $saved=$json | ConvertFrom-Json
    Check (((New-Matrix $saved.config) | ConvertTo-Json -Depth 10) -ceq $json) 'manifest roundtrip'
    $seg=$sc.Segments[0]
    Receive-SuiteEvent $r 'S93 run=old seq=1 tick_ms=1 event=setup' 0
    Check ($r.Stage -eq 0) 'ignore stale'
    function EventLine($event) { "S93 run=$($r.Nonce) seq=$($r.Seq+1) tick_ms=1 event=$event" }
    foreach ($ev in 'setup','world_done max_load_ms=500') { Receive-SuiteEvent $r (EventLine $ev) 1 }
    $r.Kind='flyover'
    Reject { Receive-SuiteEvent $r (EventLine 'view_ready fallback') 2 } 'fallback'
    Receive-SuiteEvent $r (EventLine 'view_ready created_cam=1 camera=unknown') 2
    Reject { Receive-SuiteEvent $r (EventLine 'view_ready') 2 } 'view_ready'
    Receive-SuiteEvent $r (EventLine 'motion_ready') 3
    Check ($r.Ready -eq 3 -and $notes[-1] -match 'route ready:') 'ready receipt'
    $r.Last=6
    Check ((Get-SuitePhase $r guard 5.9 6) -eq 'guard') 'before lead-in'
    Check ((Get-SuitePhase $r guard 6 6) -eq 'settle') 'three seconds from receipt'
    Reject { Get-SuitePhase $r prepare 6 5 } 'timeout'
    Reject { Get-SuitePhase $r guard 6.5 6 } 'late'
    Reject { Get-SuitePhase $r segment 7 6 } 'stale'
    Reject { Receive-SuiteEvent $r (EventLine 'release') 4 } 'early'
    $liveFile="$tmp\pad.txt"
    [IO.File]::WriteAllText($liveFile,'')
    Send-SuitePad $r 'press A'
    Send-SuitePad $r 'trigger r 0.55'
    Reset-SuitePad $r
    $parsed=@($r.Pad | ForEach-Object { "input live: $_" -replace 'press A$','press A 150 ms' })
    Assert-SuitePad $r $parsed
    Reject { Assert-SuitePad $r $parsed[0..4] } 'missing'
    $parsed[2]='input live: skipped'
    Reject { Assert-SuitePad $r $parsed } 'skip'
    [IO.File]::AppendAllText($liveFile,'partial')
    Reject { Reset-SuitePad $r } 'partial'
    Check ($r.Pad.Count -eq 7) 'failed append does not advance'
    $row=$plan.rows[0]; $dir="$tmp\run"
    $batch=@('t batch start job','t game lock held',"t starting $($row.line)","t done $($row.label) exit=0 PASS fps=1 dir=run",'t game lock released','t batch end')
    $s=@{verdict='PASS';exit=@{code='0x00000000';requested_by_gate=$true}}
    $runner="gate: $dir`nexit 0"
    Assert-Terminal $s $runner '' $batch $row $dir
    Reject { Assert-Terminal $s "gate: $dir`nexit 3" '' $batch $row $dir } 'runner'
    Reject { Assert-Terminal $s "PASS`nRESTORE FAILED`ngate: $dir`nexit 3" '' $batch $row $dir } 'restoration'
    # Held STOP is checked between rows. Even PASS plus a clean lock release
    # cannot admit a batch that was stopped before the next row.
    $stopped=$batch[0..3]+@('t STOP file present: batch ends')+$batch[4..5]
    Reject { Assert-Terminal $s $runner '' $stopped $row $dir } 'batch'
    Reject { Assert-Terminal $s $runner '' ($batch+$batch) $row $dir } 'batch'
    $start=[DateTimeOffset]::Parse('2026-01-01T12:00:00Z')
    $nonce='a'*32
    # Fill the actual Luau templates at their maximum widths without running VISE.
    function Format-Template($template,$values) {
        $parts=$template -split '%[sd]'
        Check ($parts.Count -eq $values.Count+1) 'template field count'
        $out=$parts[0]
        for ($i=0;$i -lt $values.Count;$i++) { $out+=$values[$i]+$parts[$i+1] }
        $out
    }
    $body=[regex]::Match($lua,'emit\("sample",string.format\("([^"]+)"').Groups[1].Value
    $header=[regex]::Match($lua,'vise.log\(string.format\("([^"]+)"').Groups[1].Value
    $min='-100000.000'
    $detail=Format-Template $body @($min,$min,$min,'359.99','1000.00','hour=23 minute=59','vehicle','unknown',$model)
    $longest=Format-Template $header @($nonce,'999999999','999999999','sample',$detail)
    Check ($longest.Length -eq 224 -and $longest.Length -lt 256 -and $longest -cnotmatch '[^ -~]') 'printable sample fits VISE'
    $state=@{Nonce=$nonce;Seq=999999998;Tick=0;Trace=New-Object Collections.Generic.List[string]}
    Receive-SuiteEvent $state "[INFO] $longest" 1
    Check ($state.Last -eq 1) 'worst case accepted'
    foreach ($bad in $longest.Substring(0,$longest.IndexOf('sample')+3),$longest.Substring(0,$longest.Length-1),"$longest$([char]0)",("$([char]127)"+$longest),
        $longest.Replace(" x=$min",''),$longest.Replace(" y=$min",''),$longest.Replace(" z=$min",'')) {
        Reject { Receive-SuiteEvent $state $bad 2 } '^truncated trace$'
    }
    Check ($state.Last -eq 1) 'bad sample never refreshes trace'
    $trace=@(foreach ($i in -4..301) {
        $at=$start.AddMilliseconds(100*$i).UtcDateTime.ToString('o')
        $what=if ($i -lt 0) { @('setup','world_done max_load_ms=500','view_ready','motion_ready')[$i+4] }
            elseif ($i -eq 301) { 'release' } else { $sample.Replace('x=0.',"x=$i.") }
        "$at S93 run=$nonce seq=$($i+5) tick_ms=$($i+5) event=$what"
    })
    $entry=$m.scenes[1]
    Assert-Trace $trace $nonce $entry $start $start.AddSeconds(30)
    Reject { Assert-Trace ($trace -replace 'max_load_ms=500','max_load_ms=20000') $nonce $entry $start $start.AddSeconds(30) } 'collision/load timeout'
    Reject { Assert-Trace ($trace -replace 'driver=1','driver=0') $nonce $entry $start $start.AddSeconds(30) } 'seat'
    Reject { Assert-Trace ($trace -replace 'x=100.000 ','x=0.000 ') $nonce $entry $start $start.AddSeconds(30) } 'checkpoint.*receipt time.*sampling artefact.*radius'
    Reject { Assert-Trace ($trace -replace 'actor=vehicle','actor=ped') $nonce $entry $start $start.AddSeconds(30) } 'seat'
    Reject { Assert-Trace ($trace -replace 'actor=vehicle','actor=vehicle indoors=true') $nonce $entry $start $start.AddSeconds(30) } 'truncated trace'
    Reject { Assert-Trace ($trace -replace ' z=0.000','') $nonce $entry $start $start.AddSeconds(30) } 'truncated trace'
    Reject { Assert-Trace ($trace -replace 'model=0x',"model=$([char]0)0x") $nonce $entry $start $start.AddSeconds(30) } 'truncated trace'
    Reject { Assert-Trace ($trace -replace 'event=sample .*','event=sam') $nonce $entry $start $start.AddSeconds(30) } 'truncated trace'
    $flight=$trace -replace 'actor=vehicle','actor=ped' -replace 'view_ready','view_ready created_cam=1 camera=unknown'
    Assert-Trace $flight $nonce $m.scenes[5] $start $start.AddSeconds(30)
    Reject { Assert-Trace ($flight -replace 'created_cam=1','created_cam=unknown') $nonce $m.scenes[5] $start $start.AddSeconds(30) } 'missing camera'
    $span=@{name='city';duration_ms=30000;scored_us=30000000;intervals=@(,@(-100,900,$true))}
    $s.board=@{eligibility=@{schema='vicity-eligibility/2';confidence='row';segments=@($span)};figures=@{rows_left_out=0}}
    $s.segments=@(@{name='city';start='2026-01-01T12:00:00Z';end='2026-01-01T12:00:30Z';world_step='confirmed'})
    $ready="2026-01-01T11:59:59.950Z  INFO gate.ps1: route ready: city run=$nonce camera=unknown"
    Reject { Assert-Window $s city @($ready) $trace $entry } 'exposure'
    $lines=@($ready.Replace('59.950','57.000'))
    $lines+=@('2026-01-01T12:00:00Z  INFO gate.ps1: segment city starts','2026-01-01T12:00:30Z  INFO gate.ps1: segment city ends')
    foreach ($time in '11:59:30','12:00:01','12:00:30') {
        Reject { Assert-Window $s city ($lines+"2026-01-01T${time}Z Present did not plainly succeed") $trace $entry } 'say-once'
    }
    $GateRoot=$tmp
    Check ((Get-Arm $plan $row $dir $batch $entry).why -match 'found 0') 'missing label'
    foreach ($time in '123456','123457') { New-Item -ItemType Directory "$tmp\20260101-$time-L20-$($row.label)" | Out-Null }
    Check ((Get-Arm $plan $row $dir $batch $entry).why -match 'found 2') 'duplicate label'
    # A complete fake held arm, with a bad present just outside the end.
    $row=$plan.rows[3]; $label=$row.label
    $dir="$tmp\20260101-120000-L20-$label"
    $Lab=$tmp
    New-Item -ItemType Directory -Path $dir,"$tmp\logs" | Out-Null
    $s.person_input=$null
    $s.start=$s.segments[0].start
    $s.identity=@{label="L20-$label";scenario='s93-v1-city';build=@{vicity_sha256=$plan.builds.A;input="scenario:$($row.scenario)"
        lane_sha256=$plan.lane_sha256;replacement_sha256=$plan.replacement_sha256
        save=$cfg.save;title_sha256='1'*64;launcher_sha256='2'*64}}
    $s.adapter=@{name='AMD Radeon RX 9070 XT'}
    $s.settings=@{'gate.pictures'='off';'gate.audited_scene'='2560x1440 to 2560x1440';VICITY_CACHE_DIR=$cfg.cache;'gate.max_background_cpu_percent'='12'}
    $s | ConvertTo-Json -Depth 10 | Set-Content "$dir\summary.json"
    @("gate: $dir",'exit 0') | Set-Content "$tmp\logs\$label.log"
    [IO.File]::WriteAllText("$tmp\logs\$label.err",'')
    $batch=@('t batch start job','t game lock held',"t starting $($row.line)","t done $label exit=0 PASS fps=1 dir=$(Split-Path -Leaf $dir)",'t game lock released','t batch end')
    $batch | Set-Content "$tmp\logs\job.batch.log"
    foreach ($f in 'gate-lines.txt','s93-source.log','background-cpu.json','input-live.txt','perf.csv','suite.luau') { Set-Content "$dir\$f" 'stub' }
    $values=@('game: texture_detail = full','game: lod_scale = 1.5','game: grass_lod = 1.5','game: small_cull_threshold = 0',
        'game: rt_dynamic_shadows = on','game: global_illumination_quality = high','VICITY_MNK=0','VICITY_RENDER_AUDIT=1')
    foreach ($key in 'texture_streaming_quality','directional_shadow_quality','reflection_quality','volumetrics_quality','particle_quality','hair_gpu_memory_budget','rt_directional_shadows') {
        $values+="game: $key = ultra"
    }
    $actualFolder="$tmp\A\shader-replace"
    $values+="VICITY_SHADER_REPLACE=$actualFolder"
    Reject { Assert-SuiteQuality $values "$tmp\B\shader-replace" } 'effective VICITY_SHADER_REPLACE'
    Reject { Assert-SuiteQuality ($values -replace 'ultra','low') $actualFolder } 'Ultra'
    $values | Set-Content "$dir\settings.txt"
    $trace | Set-Content "$dir\s93.log"
    $log=$lines+@("t  INFO gate.ps1: suite hashes $($plan.hashes)",
        't  INFO gate.ps1: measurement ends at 40 s: the scenario is done','pad parsed=7 consumption=unknown',
        'wait for every pipeline being made on=true','RT audit active: host top level built',
        '2026-01-01T12:00:00.500Z  INFO RT audit: submitted streamed triangles frame=1 triangles=20')
    Check ((Assert-Window $s city $log $trace $entry) -eq 20) 'no Present warning'
    foreach ($ms in 29999,30500) {
        $span.duration_ms=$ms
        Reject { Assert-Window $s city $log $trace $entry } 'duration'
    }
    $span.duration_ms=30499
    $s.segments[0].end='2026-01-01T12:00:30.499Z'
    $longTrace=$trace -replace '12:00:30.0000000Z','12:00:30.4990000Z' -replace '12:00:30.1000000Z','12:00:30.5990000Z'
    $longTrace=$longTrace -replace '12:00:29.9000000Z','12:00:30.0000000Z'
    Check ((Assert-Window $s city ($log -replace '2026-01-01T12:00:30Z',$s.segments[0].end) $longTrace $entry) -eq 20) '30499 ms accepted'
    $span.duration_ms=30000
    $s.segments[0].end='2026-01-01T12:00:30Z'
    $log+='2026-01-01T12:00:30.001Z Present did not plainly succeed'
    $log | Set-Content "$dir\vicity.log"
    $arm=Get-Arm $plan $row "$tmp\archive" $batch $entry
    Check ($arm.stream -eq 20 -and !$arm.why.Count) "held archive $($arm.why)"
    foreach ($key in 'lane_sha256','replacement_sha256') {
        foreach ($value in $null,('e'*64)) {
            $s.identity.build[$key]=$value
            $s | ConvertTo-Json -Depth 10 | Set-Content "$dir\summary.json"
            $wrong=Get-Arm $plan $row "$tmp\$key-$([bool]$value)" $batch $entry
            Check (!$wrong.summary -and $wrong.why -match $key) "reject missing or changed $key before compare"
        }
        $s.identity.build[$key]=$plan.$key
    }
    $s | ConvertTo-Json -Depth 10 | Set-Content "$dir\summary.json"
    $log+='2026-01-01T11:58:00Z Present did not plainly succeed'
    $log | Set-Content "$dir\vicity.log"
    $badArm=Get-Arm $plan $row "$tmp\bad-present" $batch $entry
    Check ($badArm.why -match 'say-once') 'boot Present rejection propagated'
    $clock=[Diagnostics.Stopwatch]::StartNew()
    $logPath="$tmp\vise.log"
    # Raw [INFO] records, sequence 165 from each r3 s93-source.log.
    foreach ($hex in @(
        '5b494e464f5d205339332072756e3d3938353438316633623035333461373739323036343462386433613835613762207365713d313635207469636b5f6d733d3135333133206576656e743d73616d706c6520686f75723d3132206d696e7574653d30207961773d362e3238333138333537343637363531342073706565643d302e303030303034313838303033333630333035343536207065643d8ead3d5d911f9c0110af246b03000200206163746f723d8ead3d5d911f9c0110af246b0300020020637265617465645f63616d3d756e6b6e6f776e20696e646f6f72733d756e6b6e6f776e20776561746865723d756e6b6e6f776e20793d3738392e383337313538323033'
        '5b494e464f5d205339332072756e3d3330643135643038633438623431316139343137313261623062323038643864207365713d313635207469636b5f6d733d3135303839206576656e743d73616d706c6520686f75723d3132206d696e7574653d30207961773d362e3238333138353030353138373938382073706565643d302e303030303036313837333736363931363838363033207065643dada3e0800fae14d4d9b1246b03000200206163746f723dada3e0800fae14d4d9b1246b0300020020637265617465645f63616d3d756e6b6e6f776e20696e646f6f72733d756e6b6e6f776e20776561746865723d756e6b6e6f776e20793d3738392e383336393735303937'
    )) {
        $bytes=[byte[]]([regex]::Matches($hex,'..') | ForEach-Object { [Convert]::ToByte($_.Value,16) })
        [IO.File]::WriteAllBytes($logPath,($bytes+[byte]10))
        $cut=@{Source=Get-SuiteCursor $logPath 0;Nonce=[Text.Encoding]::ASCII.GetString($bytes,15,32)
            Seq=164;Tick=0;Trace=New-Object Collections.Generic.List[string]}
        Reject { Read-SuiteTrace $cut } '^truncated trace$'
        Check (!$cut.Last -and $cut.Seq -eq 164) 'cut scout line rejected before advancing'
    }
    $reader=@{Log=$logPath;Offset=0L;Buffer='';Nonce=$nonce;Seq=0;Tick=0;Trace=New-Object Collections.Generic.List[string]}
    [IO.File]::WriteAllText($logPath,"S93 run=$nonce seq=1 tick_ms=1 event=sam")
    $reader.Source=Get-SuiteCursor $logPath 0
    Read-SuiteTrace $reader
    Check ($reader.Seq -eq 0) 'partial line buffered'
    [IO.File]::AppendAllText($logPath,"$($sample.Substring(3))`n")
    Read-SuiteTrace $reader
    Check ($reader.Seq -eq 1) 'complete line'
    [IO.File]::WriteAllText($logPath,'')
    Reject { Read-SuiteTrace $reader } 'rotated'
    # Reproduce batch21 fields and run21 defaults/overrides without launching either.
    $Install="$tmp\bench"
    $savePreset="$Install\saves\presets\progress-70"
    $Foreground=$true; $MaxBackgroundCpuPercent=12; $PlayLines=2; $PlayDraws=1000
    $iniSet=@{D_lod_scale='0.5'}; $over=@{}
    $docs=@(Get-Content -LiteralPath "$Here\README.md" | Where-Object { $_ -match '^(s93-probe01|full01-warm-first-1-A-house)\|' } |
        ForEach-Object { $_.Replace('<LAB>',$tmp).Replace('<ROUTES>',$tmp) })
    Check ($docs.Count -eq 2 -and $docs[1] -ceq $plan.rows[0].line.Replace('job-warm-','full01-warm-')) 'README Plan row matches generated row'
    foreach ($line in ($docs+$plan.rows.line)) {
        $fields=$line.Split('|')
        $Exe=$fields[1]
        Check ($fields[2] -ceq 'native1440' -and $fields[3] -ceq 'off' -and (Test-Path -LiteralPath $Exe)) 'held row mode and engine'
        $Set=@{CacheDir=$fields[7];Profile='Ultra';Resolution='1440p'}
        $More=@{VICITY_RENDER_AUDIT='1';VICITY_SUBRENDER_WORKERS='5';VICITY_ANISOTROPY='16';VICITY_THEME_ACCENT='#FF802B'
            VICITY_THEME_BG='#101013';VICITY_SHADER_REPLACE=$fields[5]}
        foreach ($kv in $fields[4].Split(',')) {
            $k,$v=$kv -split '=',2
            $More[$k]=$v.Replace(';',',')
        }
        $sc=Read-Scenario $fields[6]
        $route=Get-SuiteRoute $m $tmp $fields[6] $sc $policy
        Check ($route.Probe -eq ($fields[0] -eq 's93-probe01') -and $route.Probe -eq ($fields[8] -eq 'shot')) 'probe and timed row'
        Assert-SuiteOptions $policy
    }
    Check ($over.D_lod_scale -eq 'Profile') 'clear detail override'
    $Set.Profile='Low'
    Reject { Assert-SuiteOptions $policy } 'setting conflict'
    $Set.Profile='Ultra'
    Reject { $Install="$tmp\wrong"; Assert-SuiteOptions $policy } 'install differs'
    Reject { $savePreset="$tmp\progress-70"; Assert-SuiteOptions $policy } 'preset differs'
    Reject { $More=$More.Clone(); $More.Remove('VICITY_ALIAS_SHARE'); Assert-SuiteOptions $policy } 'missing.*VICITY_ALIAS_SHARE'
    Reject { $More=$More.Clone(); $More.VICITY_EXTRA='0'; Assert-SuiteOptions $policy } 'extra.*VICITY_EXTRA'
    Reject { $More=$More.Clone(); $More.VICITY_THEME_BG='#10101a'; Assert-SuiteOptions $policy } 'value differs.*VICITY_THEME_BG'
    Reject { $More=$More.Clone(); $More.Remove('VICITY_SHADER_REPLACE'); Assert-SuiteOptions $policy } 'missing.*VICITY_SHADER_REPLACE'
    Reject { $More=$More.Clone(); $More.VICITY_SHADER_REPLACE='other'; Assert-SuiteOptions $policy } 'beside the exe'
    Reject { $More=$More.Clone(); $More.VICITY_SHADER_REPLACE+='\'; Assert-SuiteOptions $policy } 'beside the exe'
    Reject { $Exe="$tmp\missing.exe"; $More=$More.Clone(); $More.VICITY_SHADER_REPLACE="$tmp\shader-replace"; Assert-SuiteOptions $policy } 'missing replacement folder'
    [IO.File]::WriteAllText("$($More.VICITY_SHADER_REPLACE)\vignette\a",'changed')
    Reject { Assert-SuiteOptions $policy } 'replacement digest differs'
    [IO.File]::WriteAllText("$($More.VICITY_SHADER_REPLACE)\vignette\a",'')
    # A lane using just the held defaults, a different preset and no row extras.
    $minimal=ConvertFrom-Json -InputObject $example
    $minimal.preset='test-save'
    foreach ($key in 'VICITY_SHADER_OPT','VICITY_ALIAS_SHARE') {
        $minimal.more.psobject.Properties.Remove($key)
        $More.Remove($key)
    }
    [IO.File]::WriteAllText("$tmp\minimal.json",($minimal | ConvertTo-Json))
    $five=Read-SuiteLane "$tmp\minimal.json"
    $sc=Read-Scenario "$tmp\probe.scenario"
    $sc.Save='test-save'
    $savePreset="$Install\saves\presets\test-save.zip"
    $probeRoute=Get-SuiteRoute $m $tmp "$tmp\probe.scenario" $sc $five
    Assert-SuiteOptions $five
    Check ($probeRoute.Probe -and $five.More.Count -eq 5) 'five held defaults and lane-specific preset'
    $ok=Invoke-TestLoop happy
    Check ($ok.why -eq 'the scenario is done' -and !$ok.rejections.Count -and $ok.suite.Stage -eq 5) "complete flight with watched script locked against reload ($($ok.why))"
    $order=@($ok.notes -match '^route ready:|^segment ' )
    Check ($order.Count -eq 3 -and $order[0] -like 'route ready:*' -and $order[1] -like '* starts' -and $order[2] -like '* ends' -and
        $ok.suite.Trace[-1] -match 'event=release' -and $ok.suite.Tick/1000 -gt $ok.suite.Ended) 'ready, start, end, release'
    $window=$ok.ran[0]
    Check ($window.From -eq $ok.suite.Ready+3.125 -and $window.To-$window.From -eq 30) 'fresh marker after guard and full duration'
    Check ($ok.fake.cpu -eq $window.From -and $ok.cpu[0].From -eq 0 -and $ok.cpu.Count -eq 30 -and $ok.cpu[-1].From -eq 29) 'CPU starts at marker and covers segment'
    Check (@($ok.suite.Pad -eq 'press A').Count -eq 3) 'play detection wins over fourth press'
    $cap=Invoke-TestLoop cap
    Check (@($cap.suite.Pad -eq 'press A').Count -eq 2) 'boot cap'
    $quit=Invoke-TestLoop 'exit'
    Check ($quit.ended -and $quit.phase -eq 'prepare' -and !$quit.ran.Count -and $quit.notes[-1] -like 'ended by itself*') 'exit while preparing'
    Check ($quit.rejections -like 'suite incomplete*') 'exit recorded as rejection'
    $quit=Invoke-TestLoop quitTimed
    Check ($quit.ended -and $quit.phase -eq 'segment' -and !$quit.ran.Count -and $quit.rejections -like 'suite incomplete*') 'exit mid-segment'
    $miss=Invoke-TestLoop missed
    Check ($miss.rejections -contains 'missed timed pad step' -and $miss.step -eq 1) 'unwritten timed step at end'
    foreach ($phase in 'prepare','guard','segment','drain') {
        $stop=Invoke-TestLoop "device-$phase"
        Check ($stop.phase -eq $phase -and $stop.why -eq 'device-loss stop' -and $stop.rejections -like 'suite incomplete*') "device stop in $phase"
    }
    foreach ($case in 'memory','stall') {
        $stop=Invoke-TestLoop $case
        Check ($stop.phase -eq 'segment' -and $stop.why -eq "$case stop" -and $stop.rejections -like 'suite incomplete*') "$case stop during segment"
    }
    $gone=Invoke-TestLoop disappear
    Check (!$gone.suite.Source -and $gone.why -match 'vise.log' -and $gone.rejections.Count) 'vanished log before pin'
    $vanished=Invoke-TestLoop vanished
    Check ($vanished.rejections -like 'VISE source archive failed:*') 'lost pinned log recorded after loop'
    $failures=@{truncated='truncated trace';lateStart='late start';noEvidence='missing load evidence';timeout='release timeout';early='early release';missing='missing VISE';failure='failure actor lost'
        nonce='readiness timeout';late='readiness timeout';duplicate='trace loss or duplicate';stale='stale trace'
        collision='collision/load timeout';rotate='VISE log rotated'}
    foreach ($case in $failures.Keys) {
        $failed=Invoke-TestLoop $case
        Check ($failed.why -match $failures[$case] -and $failed.why -in $failed.rejections -and
            ($case -eq 'timeout' -or !$failed.suite.Start)) "$case rejected ($($failed.why))"
    }
    $failed=Invoke-TestLoop append
    Check ($failed.why -match 'pad write .*failed' -and $failed.fake.retries -eq 4 -and $failed.step -eq 0 -and
        $failed.suite.Pad[-1] -eq 'press Y 100') "failed timed append ($($failed.why))"
    $retry=Invoke-TestLoop retry
    Check ($retry.why -eq 'the scenario is done' -and $retry.fake.retries -eq 1 -and @($retry.suite.Pad -eq 'trigger r 0.55').Count -eq 1) 'transient append retried once'
    $partial=Invoke-TestLoop partial
    Check ($partial.why -match 'partial pad write' -and $partial.suite.Pad[-1] -eq 'stick l 0 0' -and $partial.phase -eq 'drain') 'partial neutral reset rejected'
    function Get-Arm($plan,$row,$dest) {
        if ($row.id -eq 'city' -and $row.side -eq 'B') { return @{why=@('missing drive')} }
        $fig=@{fps=@{average=1};frame_ms=@{p99=2;longest=3};over_50_ms_per_minute=0;over_100_ms_per_minute=0}
        if ($row.id -eq 'house' -and $row.side -eq 'A') { $fig.frame_ms.p99=$null }
        if ($row.id -eq 'water' -and $row.side -eq 'B') { $fig.fps.average='1' }
        if ($row.id -eq 'sunset') { $fig.Remove('over_50_ms_per_minute') }
        $reasons=@()
        if ($row.id -eq 'wet-night' -and $row.side -eq 'A') { $reasons=$badArm.why }
        @{why=$reasons;shared='same';terminal=$true;summary=@{start=$row.label;board=@{figures=$fig}}}
    }
    function Invoke-Pair($a,$b,$output,$repeat) {
        Check ($output -like '*.diagnostic-only') 'label raw compare files'
        @{comparable=$true;refused=$false}
    }
    New-Item -ItemType Directory $Job | Out-Null
    $Lab=$tmp
    Check ((Collect-Matrix $plan) -eq 2) 'incomplete suite'
    $records=@(Get-Content "$Job\results.jsonl" | ForEach-Object { $_ | ConvertFrom-Json })
    Check ($records.Count -eq 7 -and !$records[1].route_observed -and !$records[1].'B-A'.Count -and $records[2].'B-A'.Count -eq 5) 'no pairing across holes'
    Check ([IO.File]::ReadAllBytes("$Job\results.jsonl")[0] -eq 123) 'BOM-free results'
    foreach ($record in $records) {
        Check ($record.status -ceq 'diagnostic only / validated=false / tested 0 of 7' -and $record.validated -eq $false) 'diagnostic row'
    }
    foreach ($i in 0,3,6) {
        Check (!$records[$i].'B-A'.Count -and $records[$i].reasons -match 'non-numeric') 'invalid figures withhold delta'
    }
    Check (!$records[4].route_observed -and !$records[4].'B-A'.Count -and $records[4].reasons -match 'say-once') 'Present blocks comparison'
    "Suite checks passed ($passed)"
} finally {
    if ([IO.Path]::GetDirectoryName($tmp) -eq [IO.Path]::GetTempPath().TrimEnd('\') -and (Split-Path -Leaf $tmp) -match '^[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $tmp -Recurse -Force
    }
}
