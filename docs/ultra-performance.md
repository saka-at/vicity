# Ultra detail and pipeline readiness

## Picture settings

The Home screen shows the active detail preset and both distance multipliers.
A detail preset takes precedence over the profile. An individual Detail setting
takes precedence over either. For example, an Ultra profile with High detail
still uses High detail distances. **Apply Ultra** previews the manual settings
that will return to the preset. It leaves unrelated preferences alone.

Ultra uses full textures, 1.5× world and grass detail, a zero small-object
cull threshold and the existing High global illumination setting. Under
**Detail → World**, choose **Auto** for 16× with Ultra and full textures, or
the original values on other presets. **Original** keeps the game's limits
on all presets. **1×**, **2×**, **4×**, **8×** and **16×** set an explicit
maximum, even if a particular sampler was originally higher. This applies
only to ordinary mipmapped anisotropic samplers and preserves the filter type.
Comparison, minimum, maximum, fixed-level, linear and point samplers keep their
original settings. See [Microsoft's sampler fields](https://learn.microsoft.com/en-us/windows/win32/api/d3d12/ns-d3d12-d3d12_sampler_desc).

Use the Detail categories to adjust individual texture distances, geometry,
foliage, shadows, water and lighting. Advanced choices mirror experimental F10
controls. Some are scene-specific or take effect only after a restart. Store a
known setup in a profile slot and change one variable at a time. Returning an
independent control to **Profile** releases the launcher's override. An F10
change made after that override is preserved.

Press **Ctrl+K** to find a setting. **F3** cycles through the compact overlay,
details, FPS alone and hidden. **F10** opens settings in the game. The detailed
view shows graphics pipeline readiness when observations are available.
Measure throughput with frame generation off and an uncapped frame rate.

**Graphics → Frame rate → Render threads** controls CPU recording workers.
Auto leaves the engine choice in place, except on an AMD RDNA4 card (RX
9000, Radeon AI PRO R9700) when the launcher knows the scene and it is at
least 1920x1080 pixels, where the launchers pick five. The scene is the
output size times the upscaler's scale on each side; with the upscaler Off
it counts as the output size only in Series X mode, since in Series S mode
the game picks its own scene. On an RX 9070 XT with a Ryzen 7 9800X3D (16
threads, the only CPU measured), five was 0.86 ms a frame faster than eight
with a 2560x1440 scene and 0.60 ms with 1920x1080, both limited by the GPU;
with a 640x360 scene (1080p with FSR Ultra Performance), where the CPU
limits, eight was 1.28 ms faster. Smaller scenes keep the engine choice, as
do scenes the launcher does not know: the game's own size, ultrawide sizes,
the game's own upscaler, Off in Series S mode and any advanced switch that
sets the size or the upscaler (such as RESOLUTION, UPSCALER or
UPSCALER_SCALE), even to the launcher's own value, as well as other cards
(not measured). Five allows the title to schedule GPU compute in parallel
with graphics. Six to eight increase CPU recording capacity and disable that
overlap because the title has twelve tracking slots. With async compute the
title needs one plus twice the worker count. Benchmark each choice on the
same save and camera path. The result depends on the workload. **Complete**
compilation waits for a new graphics pipeline while **Smooth** can omit a
repeated draw after its time budget expires. Complete can cause a pause the
first time a new effect appears.

The Home shortcuts select these paths. The two values on the Home strip are
the requested scene and output sizes, in that order. A dash means the engine
or an advanced override decides the scene size.

| Shortcut | Scene | Output | Processing |
|---|---|---|---|
| 1080p | 1920 × 1080 | 1920 × 1080 | Series X temporal resolve at 1.0, host upscaling and frame generation off |
| 1440p | 1920 × 1088 | 2560 × 1440 | FSR at 75%, rounded to the nearest 16-pixel tile |
| 4K | 2560 × 1440 | 3840 × 2160 | FSR Quality |

The retail Series X renderer normally starts at two thirds of the output
dimensions. Its scalingMode controls a later pass. A full-size swap chain or
setting that pass to 1/1 alone does not establish a native scene. The native
shortcut sets `VICITY_NATIVE_1080=1` for the supported 1080p configuration.
The engine verifies the title hash and the renderer initializer in memory
before requesting a 1.0 scene scale. Game keeps the original behavior.
Set `VICITY_RENDER_AUDIT=1` to log the depth, colour and viewport dimensions
for the multi-target geometry passes. Check the actual dispatch sizes for FSR.

**Graphics → Upscale quality** controls the internal render resolution.
**Depth of field** controls focus blur, and **Vignette** darkens the edges.
Change one at a time. Changing the filtering level or a shader effect can
make the first start slower while the driver builds the new variants.

To keep the Ultra viewing distance on the **High** detail preset, set both
world and grass detail to **1.5**, textures to **full**, texture streaming
to **ultra** and anisotropic filtering to **8×**. This leaves lighting,
shadows and other effects at the game's High defaults. A saved slot makes
it easy to compare the two looks in the same scene.

On the RX 9070 XT, the 1080p daylight checks used FSR Quality. One separate
test changed to FSR Ultra Quality, 16× filtering and disabled both depth of
field and vignette on the High setup above. The driver reported a hung
device before the test reached its scoring window. The cause is unresolved.
The benchmark results exclude that combination.

## What stays ready

1. The engine reads recorded pipeline creation data, stored shaders and known
   quad variants. A key alone cannot create a usable pipeline. Unrecognized
   keys do not cause speculative shaders or extra draw calls.
2. The normal workers validate and build the queued pipelines. A bounded set
   of graphics pipelines stays alive so the first draw can use the completed
   driver object. The first launch can use matching entries from the bundled
   1,970-key list. Before consulting it, the engine fills remaining space
   with masked and ordinary versions of pipelines from actual fading draws.
   Local first requests take priority. Up to one eighth of the budget
   (at most 512 entries) goes to the most costly late requests before the
   rest of the history in first-use order. Only usable graphics jobs can
   consume the spare slots for predictions and bundled hints. A session
   summary distinguishes late pipelines already selected for warmup, others
   with known recipes and requests absent from the replay list.
   The existing compute path, driver workarounds and mandatory waits still apply.
3. The cache writer combines up to 8,192 distinct observed keys with the most
   recent session first. It writes a checksummed `resident-graphics-v1.txt`
   beside the existing pipeline cache through a temporary file. An unreadable
   or corrupt file falls back to the bundled hints.
4. The per-device root signature cache keys on the complete serialized layout
   and retains up to 4,096 entries. Graphics and compute binding state stays
   independent, including command list and descriptor heap resets. See
   [Microsoft's binding rules](https://learn.microsoft.com/en-us/windows/win32/direct3d12/using-a-root-signature)
   and [AMD's RDNA performance guide](https://gpuopen.com/learn/rdna-performance-guide/).

| Minimum usable RAM | Minimum available RAM at startup | Maximum extra graphics pipelines |
| --- | --- | --- |
| 47 GiB | 16 GiB | 8,192 |
| 30 GiB | 12 GiB | 6,144 |
| 30 GiB | 10 GiB | 4,096 |
| 23 GiB | 8 GiB | 2,048 |
| Below these limits or unknown | — | 0 |

These are object counts. Actual memory use depends on the driver. To compare
with normal graphics object lifetimes, set `VICITY_PRELOAD_GRAPHICS=0` for one
process. A positive integer lowers the automatic cap. To keep the original
texture filtering, set `VICITY_ANISOTROPY=0`. An explicit Advanced switch
overrides the menu. Clear that switch to use the menu again.

## Measuring changes

Use the [gate](../tools/gate/README.md) with the same save, replay, engine
dependencies, driver, profile, render scale, overlay and capture policy. Keep
the cache warm. Separate the first learning run from subsequent runs. Alternate
builds, leave the timing hooks off for FPS comparisons and record frame-time
percentiles as well as FPS. Changing details can introduce new shader variants.

* `without_a_stored_shader` counts recipes unavailable to the replay. The
  adjacent elapsed time covers queue preparation, not the entire launch.
* `graphics first uses since startup` reports cumulative observations.
  `loaded` counts retained objects. `ready / asked` counts graphics first
  requests served immediately. A wait may resolve before the draw deadline.
  `pending` counts first requests still unready after the allowed wait.
* The periodic wait report counts waits of at least 1 ms across workers.
  Its summed duration can overlap. `dropwhy` reports draws and indirect
  executions left out while pipelines were being made. Multiple operations
  can belong to a single frame.
* `pipeline root signatures` reports cache reuse and driver calls. Concurrent
  misses can create the same layout twice. Cumulative worker time and object
  reuse cannot establish a frame-time saving.
