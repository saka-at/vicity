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
$notes=New-Object Collections.Generic.List[string]
$tmp=Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $src=$root93
    $m=Get-SuiteManifest $src
    $path="$src\sunset.scenario"
    $sc=Read-Scenario $path
    Reject { Get-SuiteRoute $m $src $path $sc } 'unresolved'
    $sc.Name='s93-scout-probe'; $sc.Segments[0].Time=@(12,0)
    $r=Get-SuiteRoute $m $src $path $sc
    Check $r.Scout 'local probe'
    $sc.Save='other'
    Reject { Get-SuiteRoute $m $src $path $sc } 'header'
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
        if ($entry.seat) { $entry.setup=@('0 press Y 100'); $entry.model='123' }
        $entry.heading_deg=0
        $entry.camera='test 0 0 60'
        $route=Get-SuiteRoute $m $tmp $path $sc
        $lua=Get-SuiteLua $route $sc.Segments[0]
        Check ($lua -notmatch '@\w+@' -and !$route.Scout -and $lua.Contains($route.Nonce)) "render $id"
        if ($id -eq 'city') {
            $entry.pins[1]=@(0,0,0)
            Reject { Get-SuiteRoute $m $tmp $path $sc } 'overlap'
            $entry.pins[1]=@(100,0,0)
            $entry.setup=@('1 trigger x 1')
            Reject { Get-SuiteRoute $m $tmp $path $sc } 'neither'
            $entry.setup=@('0 press Y 100')
        }
    }
    $m | ConvertTo-Json -Depth 10 | Set-Content "$tmp\routes.json"
    $reporter="$tmp\stub.txt"
    Set-Content $reporter 'vicity-eligibility/2' -Encoding ascii
    $Job="$tmp\job"
    $cfg=[ordered]@{name='job';size='Smoke3';lane='warm';pairs=1;seed='a'*64;save='b'*64;reporter=Get-Sha256 $reporter
        a=$path;b=$reporter;cache=$tmp;repeat=$false;shot=$false}
    $plan=New-Matrix $cfg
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
    foreach ($ev in 'setup','world_done') { Receive-SuiteEvent $r (EventLine $ev) 1 }
    $r.Kind='flyover'
    Reject { Receive-SuiteEvent $r (EventLine 'view_ready fallback') 2 } 'fallback'
    Receive-SuiteEvent $r (EventLine 'view_ready created_cam=3 camera=unknown') 2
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
    Reject { Assert-Terminal $s $runner '' ($batch+'STOP file') $row $dir } 'batch'
    Reject { Assert-Terminal $s $runner '' ($batch+$batch) $row $dir } 'batch'
    $start=[DateTimeOffset]::Parse('2026-01-01T12:00:00Z')
    $nonce='a'*32
    $trace=@(foreach ($i in -4..301) {
        $at=$start.AddMilliseconds(100*$i).UtcDateTime.ToString('o')
        $what=if ($i -lt 0) { @('setup','world_done','view_ready','motion_ready')[$i+4] }
            elseif ($i -eq 301) { 'release' } else { "sample actor=1 ped=2 driver=2 vehicle=1 model=123 speed=1 yaw=0 x=$i y=0 z=0" }
        "$at S93 run=$nonce seq=$($i+5) tick_ms=$($i+5) event=$what"
    })
    $entry=$m.scenes[1]
    Assert-Trace $trace $nonce $entry $start $start.AddSeconds(30)
    Reject { Assert-Trace ($trace -replace 'driver=2','driver=3') $nonce $entry $start $start.AddSeconds(30) } 'seat'
    Reject { Assert-Trace ($trace -replace 'x=100 ','x=0 ') $nonce $entry $start $start.AddSeconds(30) } 'checkpoint'
    Reject { Assert-Trace ($trace -replace 'actor=1','actor=1 indoors=true') $nonce $entry $start $start.AddSeconds(30) } 'indoor'
    $span=@{name='city';duration_ms=30000;scored_us=30000000;intervals=@(,@(-100,900,$true))}
    $s.board=@{eligibility=@{schema='vicity-eligibility/2';confidence='row';segments=@($span)};figures=@{rows_left_out=0}}
    $s.segments=@(@{name='city';start='2026-01-01T12:00:00Z';end='2026-01-01T12:00:30Z';world_step='confirmed'})
    $ready="2026-01-01T11:59:59.950Z  INFO gate.ps1: route ready: city run=$nonce camera=unknown"
    Reject { Assert-Window $s city @($ready) $trace $entry } 'exposure'
    $lines=@($ready.Replace('59.950','57.000'),'2026-01-01T12:00:01Z Present did not plainly succeed')
    $lines+=@('2026-01-01T12:00:00Z  INFO gate.ps1: segment city starts','2026-01-01T12:00:30Z  INFO gate.ps1: segment city ends')
    Reject { Assert-Window $s city $lines $trace $entry } 'plainly'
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
        save=$cfg.save;title_sha256='1'*64;launcher_sha256='2'*64}}
    $s.adapter=@{name='AMD Radeon RX 9070 XT'}
    $s.settings=@{'gate.pictures'='off';'gate.audited_scene'='2560x1440 to 2560x1440';VICITY_CACHE_DIR=$tmp;'gate.max_background_cpu_percent'='12'}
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
    Reject { Assert-SuiteQuality ($values -replace 'ultra','low') } 'Ultra'
    $values | Set-Content "$dir\settings.txt"
    $trace | Set-Content "$dir\s93.log"
    $log=@($lines -replace '12:00:01Z','12:00:30Z')+@("t  INFO gate.ps1: suite hashes $($plan.hashes)",
        't  INFO gate.ps1: measurement ends at 40 s: the scenario is done','pad parsed=7 consumption=unknown',
        'wait for every pipeline being made on=true','RT audit active: host top level built',
        '2026-01-01T12:00:00.500Z  INFO RT audit: submitted streamed triangles frame=1 triangles=20')
    $log | Set-Content "$dir\vicity.log"
    $arm=Get-Arm $plan $row "$tmp\archive" $batch $entry
    Check ($arm.stream -eq 20 -and !$arm.why.Count) "held archive $($arm.why)"
    $clock=[Diagnostics.Stopwatch]::StartNew()
    $logPath="$tmp\vise.log"
    $reader=@{Log=$logPath;Offset=0L;Buffer='';Nonce=$nonce;Seq=0;Tick=0;Trace=New-Object Collections.Generic.List[string]}
    [IO.File]::WriteAllText($logPath,"S93 run=$nonce seq=1 tick_ms=1 event=sam")
    $reader.Source=Get-SuiteCursor $logPath 0
    Read-SuiteTrace $reader
    Check ($reader.Seq -eq 0) 'partial line buffered'
    [IO.File]::AppendAllText($logPath,"ple x=1`n")
    Read-SuiteTrace $reader
    Check ($reader.Seq -eq 1) 'complete line'
    [IO.File]::WriteAllText($logPath,'')
    Reject { Read-SuiteTrace $reader } 'rotated'
    $Install='D:\GTA6\builds\jaxe-14\bench'
    $savePreset="$Install\saves\presets\progress-70"
    $Exe='stub'; $Foreground=$true; $MaxBackgroundCpuPercent=12; $PlayLines=2; $PlayDraws=1000
    $Set=@{CacheDir='C:\synthetic';Profile='Ultra'}
    $iniSet=@{D_lod_scale='0.5'}; $over=@{}
    $More=@{VICITY_RENDER_AUDIT='1';VICITY_SUBRENDER_WORKERS='5';VICITY_ANISOTROPY='16';VICITY_THEME_ACCENT='#FF802B'
        VICITY_THEME_BG='#101013';VICITY_SHADER_REPLACE='D:\GTA6\vicity-run\bin\shader-replace'}
    Assert-SuiteOptions
    Check ($over.D_lod_scale -eq 'Profile') 'clear detail override'
    $Set.Profile='Low'
    Reject { Assert-SuiteOptions } 'setting conflict'
    $Set.Profile='Ultra'; $More.VICITY_SHADER_REPLACE='other'
    Reject { Assert-SuiteOptions } 'switch conflict'
    $source=[IO.File]::ReadAllText("$Here\gate.ps1")
    Check ($source.Contains('if (!$suite -and $seg.Route') -and $source.Contains('$cpuStart = $now')) 'ordinary reload only and CPU origin'
    Check ($lua.Contains('assert(age < 20') -and $source.Contains('missing VISE')) 'no collision timeout success'
    Check ($source.IndexOf('if ($run -ge $PlayLines)') -lt $source.IndexOf('if ($suite.Pad.Count -lt')) 'draw threshold wins over boot'
    function Get-Arm($plan,$row,$dest) {
        if ($row.id -eq 'city' -and $row.side -eq 'B') { return @{why=@('missing drive')} }
        @{why=@();shared='same';terminal=$true;summary=@{start=$row.label;board=@{figures=@{fps=@{average=1};frame_ms=@{p99=2;longest=3};over_50_ms_per_minute=0;over_100_ms_per_minute=0}}}}
    }
    function Invoke-Pair { @{comparable=$true;refused=$false} }
    New-Item -ItemType Directory $Job | Out-Null
    $Lab=$tmp
    Check ((Collect-Matrix $plan) -eq 2) 'incomplete suite'
    $records=@(Get-Content "$Job\results.jsonl" | ForEach-Object { $_ | ConvertFrom-Json })
    Check ($records.Count -eq 7 -and !$records[1].route_observed -and !$records[1].'B-A'.Count -and $records[2].'B-A'.Count -eq 5) 'no pairing across holes'
    "Suite checks passed ($passed)"
} finally {
    if ([IO.Path]::GetDirectoryName($tmp) -eq [IO.Path]::GetTempPath().TrimEnd('\') -and (Split-Path -Leaf $tmp) -match '^[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $tmp -Recurse -Force
    }
}
