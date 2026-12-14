$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\activity-check.ps1"
$ok = @('pipelines: draws and dispatches wait for every pipeline being made, however long on=true',
        'RT audit active: host top level built', '0 without a host pipeline (0 being made)')
$ok += 'host ray tracing, since the start refused=0 scratch_short=0 no_memory=0 tiles=0 spans refused'
$ok += 'unrelated recorder refused=1'
if (@(Get-ActivityIssues $ok).Count) { throw 'A clean fixture failed' }
if (@(Get-ActivityIssues @()).Count -ne 2) { throw 'Missing evidence passed' }
foreach ($failure in @('render audit: dropped work', 'pipeline: unavailable at first request', 'pipeline being made 1', 'host ray tracing, since the start refused=2',
        'host ray tracing, since the start tiles=12 spans refused', 'host ray tracing, since the start no_memory=1',
        'device removed:', 'HRESULT(0x887A0006)', '0x887a0005', '0x887a0007', 'host GPU failure',
        'gate.measurement_error=missing samples', 'compile-quarantine.txt skipped=2', 'DXGI_ERROR_DEVICE_HUNG', 'not run by the layer in the last 2.0 s', 'pipeline: left out pipeline=11', 'RT integrity: incomplete or over budget',
        'a wait for a memory value was not met at a present', 'present refused: unresolved queue dependencies',
        'DispatchMeshX: indirect arguments could not be executed', '82 presented with 41 generated')) {
    if (!@(Get-ActivityIssues ($ok + $failure)).Count) { throw "Missed $failure" }
}
$observed = @(Get-ActivityStreamFrames @(
    '2026-12-13T21:10:23.768189Z ERROR vicity_gpu::rt: RT integrity: stream budget exceeded frame=14429 triangles=1479369',
    '2026-12-13T21:10:58.130282Z  INFO vicity_gpu::rt: RT audit: submitted streamed triangles frame=14430 triangles=120000',
    '2026-12-13T21:11:00.001200Z ERROR vicity_gpu::rt: RT integrity: stream budget exceeded frame=14431 triangles=120001',
    '2026-12-13T21:11:58.188712Z  INFO vicity_gpu::rt: RT audit: submitted streamed triangles frame=14432 triangles=5',
    '2026-12-13T21:10:58.130282Z  INFO gate.ps1: segment coast-sunny starts',
    '2026-12-13T21:11:58.188712Z  INFO gate.ps1: segment coast-sunny ends'))
if ($observed.Count -ne 4 -or $observed[0].Segment -or $observed[3].Segment -or
    $observed[1].Segment -ne 'coast-sunny' -or $observed[1].OverBudget -or
    $observed[2].Segment -ne 'coast-sunny' -or !$observed[2].OverBudget) { throw 'Incorrect RT stream accounting' }
$stats = Get-ActivityEvidence ($ok + 'pipeline: left out pipeline=abc') $observed
if ($stats.ExclusionRecords -ne 1 -or $stats.FirstUnavailableRequests -or $stats.DroppedWorkWarnings -or
    $stats.SegmentPeakTriangles -ne 120001 -or $stats.SegmentOverBudget -ne 1 -or
    $stats.OutsideSegmentPeakTriangles -ne 1479369 -or $stats.OutsideSegmentOverBudget -ne 1) {
    throw 'Incorrect activity evidence'
}
$empty = Get-ActivityEvidence $ok @()
if ($null -ne $empty.SegmentPeakTriangles -or $empty.OutsideSegmentOverBudget) { throw 'Empty RT trace invented a peak' }
'Activity preflight tests passed'
