# 11. RADV descriptor limits, vkd3d-proton's heap layout, null descriptors, GPU reset blast radius

Date: 2026-11-28. Read-only research: no builds, no GPU, no project binaries, no vulkaninfo. Web requests carried generic
technical terms only.

Labels used below:

- **sourced**: a URL (or a file I downloaded this session; the path of the copy is the URL's content).
- **read-in-code**: file:line in the local repo.
- **measured**: a command run on this machine, with its output.
- **guess**: stated as a guess, no evidence.

How the sources were read: gitlab.freedesktop.org (Mesa) and the Mesa GitHub mirror refused automated fetches (an anti-bot page
came back; measured, not worked around). The Mesa source below was read from the Debian source mirror, Mesa **26.2.7-1**, files
`https://sources.debian.org/data/main/m/mesa/26.2.7-1/src/amd/vulkan/<file>`. The local driver is Mesa **26.2.5** (`pacman -Q mesa`
printed `mesa 1:26.2.5-1`). Whether the two differ in the code quoted here is **unmeasured**. The upstream path of each file is
`src/amd/vulkan/<file>` in the Mesa tree on gitlab.freedesktop.org. vkd3d-proton was read from
`https://raw.githubusercontent.com/HansKristian-Work/vkd3d-proton/master/<path>` (master as of today). The Vulkan spec was read from
`https://raw.githubusercontent.com/KhronosGroup/Vulkan-Docs/main/<path>` (the asciidoc source of the spec). Line numbers are those of
the downloaded copies.

## 1. Short answers

1. **Enforcement and numbers.** RADV does not enforce the per-stage or per-set descriptor count limits when a descriptor set layout
   or a pipeline layout is created: neither `radv_CreateDescriptorSetLayout` nor `radv_CreatePipelineLayout` compares a count with
   those limits (sourced, section 2.1). They are advertised limits that the spec lists as valid usage, so only the validation layer
   checks them. The reported value 8,388,606 is the formula `(2^31 - 16*24 - 4 MiB*64) / (32+32+32+64+64)`, i.e. "all descriptor
   types of a set must be addressable with a signed 32-bit offset", used for every per-stage and per-set limit (sourced). The only
   hard size checks are: the set layout size is a `uint32_t` (4 GiB, no overflow check at creation), and the *support query*
   (`vkGetDescriptorSetLayoutSupport`) uses `INT32_MAX` bytes. The descriptor buffer limits RADV reports are
   `maxDescriptorBufferBindings = maxResourceDescriptorBufferBindings = maxSamplerDescriptorBufferBindings = 32`,
   `maxResourceDescriptorBufferRange = maxSamplerDescriptorBufferRange = UINT32_MAX`, and all three address space sizes
   `0xFFFFFFFC` (about 4 GiB) (sourced). Our set layout would be 1,245,184 x 64 = 79,691,776 bytes (76 MiB) (arithmetic), far inside all of them.
2. **vkd3d-proton.** With descriptor buffers it does **not** use seven sets. It builds at most **two mutable-type sets for the
   whole CBV/SRV/UAV heap** (one "typed" mutable set and one "raw SSBO" mutable set, aliased on the same heap memory through the
   same descriptor buffer offset) plus one sampler set. Heaps are 1,000,000 descriptors (the D3D12 tier-2 constant; it hard-codes
   this, it does not expose bigger heaps in this mode). It never compares anything with `maxPerStageUpdateAfterBind*`; the only
   gate for the descriptor-buffer path is `maxResourceDescriptorBufferRange >= (1,000,001 x mutable descriptor size)` (times 2 if
   typed and raw cannot share a slot) (sourced, section 2.2). So the known-working reference is 2 x 1,000,000 descriptors in a
   pipeline layout, not 7 x 1,245,184.
3. **Layout.** (b), one shared mutable set for all resource types, is the layout that is inside the rules and is what vkd3d-proton
   does for its typed half (all of SRV, UAV, typed buffer, image, CBV in one binding, different SPIR-V variable types at the same
   set and binding). (a) as specified (7 sets, 8,716,288) exceeds the limit by 3.9 % on every counted type: it will probably be
   accepted by RADV at creation (read in code: no check) but is invalid usage by the spec, and nothing in my sources shows anyone
   running it. A middle option (a'): merge the two storage-buffer sets (SRV raw and UAV raw), giving 6 sets = 7,471,104, below
   8,388,606. See section 4 for what each needs in the SPIR-V producer.
4. **Zero-filled slots.** RADV advertises `nullDescriptor = true` and `robustBufferAccess2 = true`, `robustImageAccess2 = true`
   (sourced). RADV's own null descriptor for a buffer is **16 zero bytes**; for a sampled or storage image it is **all zero bytes
   of the descriptor size** (read: `radv_write_buffer_descriptor` and `radv_write_image_descriptor`, sourced). So a zero-filled slot is
   byte-identical to what RADV writes for a null buffer or null image, and for RADV that is the defined null descriptor (reads give
   zero, writes are discarded, per the spec text of `nullDescriptor`), not a page fault. For a **sampler** slot RADV has no null
   path (the sampler write dereferences the handle); the behaviour of an all-zero sampler slot is **unmeasured**. A page fault
   happens when the *descriptor read itself* lies outside the descriptor buffer (our measured case in research 08), which robustness does not cover (guess: no
   source read for what the shader does with an out-of-range descriptor index).
5. **GPU reset.** On this machine the GPU is a Navi21 (PCI device id 0x73bf, measured) whose MP1 IP version reads 11.0.7
   (measured). In kernel master the reset method for MP1 11.0.7 is MODE1 and `amdgpu_device_check_vram_lost` returns "lost" for any
   MODE1/BACO/legacy reset (sourced). A job timeout first tries soft recovery (no `.soft_recovery` callback exists in
   `gfx_v10_0.c` master: 0 matches, so skipped on this ASIC), then a **per-queue reset** (`gfx_v10_0_reset_kgq` for the graphics
   queue, `reset_kcq` for compute: exists in master), then a full ASIC reset (MODE1, all processes lose VRAM) if the per-queue
   reset fails or is disabled. Whether the running kernel 7.2.15 contains the per-queue reset code is **unmeasured** (I read
   kernel master). Settings: `amdgpu.gpu_recovery=0`, `amdgpu.lockup_timeout`, `amdgpu.debug_mask` (0x4 disables soft recovery,
   0x40 disables ring resets) are all **read-only at runtime** (sysfs mode `-r--r--r--`, measured) so they need a kernel command
   line or modprobe change plus reboot, i.e. root. None of them isolates one process from the compositor. `RADV_DEBUG=hang` runs
   in user space (no root) and dumps a report, it does not prevent the reset.

## 2. Evidence

### 2.1 RADV: limits, set layout size, pipeline layout (question 1)

Limit formula. `radv_physical_device.c:1687-1701` (sourced,
`https://sources.debian.org/data/main/m/mesa/26.2.7-1/src/amd/vulkan/radv_physical_device.c`):

    static size_t radv_max_descriptor_set_size()
    {
       /* make sure that the entire descriptor set is addressable with a signed 32-bit int. So the sum of all limits scaled by
        * descriptor size has to be at most 2 GiB. ... This limit is for the pipeline layout, not for the set layout, but there
        * is no set limit, so we just set a pipeline limit. */
       return ((1ull << 31) - 16 * MAX_DYNAMIC_BUFFERS - MAX_INLINE_UNIFORM_BLOCK_SIZE * MAX_INLINE_UNIFORM_BLOCK_COUNT) /
              (32 + 32 + 32 + 64 + 64);

With `MAX_DYNAMIC_BUFFERS = 16 + 8`, `MAX_INLINE_UNIFORM_BLOCK_SIZE = 4 MiB`, `MAX_INLINE_UNIFORM_BLOCK_COUNT = 64`
(`radv_constants.h:28-37`, sourced): (2147483648 - 384 - 268435456) / 224 = 1,879,047,808 / 224 = 8,388,606.29, which truncates to
**8,388,606**, the value the driver reports here (arithmetic; matches the number in research 07). Every one of
`maxPerStageDescriptor*`, `maxPerStageResources`, `maxDescriptorSet*` and the `*UpdateAfterBind*` versions is set to this one
value (`radv_physical_device.c:1836-1850` and `1991-2005`, sourced).

No enforcement at creation. `radv_CreatePipelineLayout` (`radv_pipeline_layout.c:92-121`, sourced
`.../radv_pipeline_layout.c`) allocates the layout, adds each set layout, hashes and returns `VK_SUCCESS`; the only error it can
return is `VK_ERROR_OUT_OF_HOST_MEMORY`. `radv_CreateDescriptorSetLayout` (`radv_descriptor_set.c:20-245`, sourced) computes
offsets and `set_layout->size += descriptor_count * binding.size` (line 230); its only error returns are out-of-host-memory (lines 67,
90). The size field is `uint32_t size` (`radv_descriptor_set.h`, struct `radv_descriptor_set_layout`, sourced) and there is no
overflow check. The one place `INT32_MAX` appears is `radv_GetDescriptorSetLayoutSupport` (`radv_descriptor_set.c:~336-360`,
`max_count = (INT32_MAX - size) / descriptor_size`), which only reports `supported = false`; it is a query, nothing calls it
on the create path in RADV code I read (guess for the absence of other callers: I did not search the common Vulkan runtime).

What the spec says about these limits (sourced,
`https://raw.githubusercontent.com/KhronosGroup/Vulkan-Docs/main/chapters/descriptorsets.adoc`, VUIDs
`VkPipelineLayoutCreateInfo-pSetLayouts-03036` and the following ones): "the total number of descriptors of type X accessible across
all shader stages and across all elements of pSetLayouts must be less than or equal to" the limit. This is valid usage, which the
validation layer checks and the driver does not have to. Counting rules:

- A variable-count binding counts its full `descriptorCount` (`descriptorsets.adoc` at the `VARIABLE_DESCRIPTOR_COUNT_BIT`
  paragraph, ~line 810-816, sourced).
- A `VK_DESCRIPTOR_TYPE_MUTABLE_EXT` binding "counts as one individual resource and one for every unique resource limit per
  descriptor set type that is present in the associated binding's VkMutableDescriptorTypeListEXT"
  (`chapters/interfaces.adoc:1676-1684`, sourced). For our mutable list (sampled image, uniform texel buffer, storage image, storage
  texel buffer, uniform buffer, storage buffer) every set counts 1,245,184 against the sampled-image limit, the storage-image limit,
  the uniform-buffer limit, the storage-buffer limit, and the resources limit. Seven sets give 8,716,288 against each one
  (arithmetic). Six sets give 7,471,104.

Descriptor size of a mutable binding is the maximum over its list (`radv_mutable_descriptor_type_size_alignment`,
`radv_descriptors.c:47-98`, sourced; spec: `chapters/limits.adoc:4604-4609`, sourced). `radv_GetDescriptorSetLayoutSizeEXT` returns
`set_layout->size` (`radv_descriptors.c:86-90`).

Descriptor buffer limits RADV reports (`radv_physical_device.c:2266-2302`, sourced):

| Property | Value |
|---|---|
| `maxDescriptorBufferBindings` | `MAX_SETS` = 32 (`radv_constants.h:70`) |
| `maxResourceDescriptorBufferBindings`, `maxSamplerDescriptorBufferBindings` | `MAX_SETS` = 32 |
| `maxSamplerDescriptorBufferRange`, `maxResourceDescriptorBufferRange` | `UINT32_MAX` |
| `samplerDescriptorBufferAddressSpaceSize`, `resourceDescriptorBufferAddressSpaceSize`, `descriptorBufferAddressSpaceSize` | `RADV_MAX_MEMORY_ALLOCATION_SIZE` = `0xFFFFFFFC` (`radv_constants.h:80`) |
| `descriptorBufferOffsetAlignment` | 4 |
| `bufferlessPushDescriptors`, `combinedImageSamplerDescriptorSingleArray` | true |
| descriptor sizes | buffer, sampler, accel struct 16 bytes (`static_assert` at `radv_descriptors.c:13-14`); storage image and sampled image sizes from `RADV_STORAGE_IMAGE_DESC_SIZE` and `radv_get_sampled_image_desc_size` (the 64 bytes measured in `layout.rs` is the sampled image) |

These values are what the source says, not a vulkaninfo run. The spec minimums for comparison:
`maxResourceDescriptorBufferBindings` min 1, `maxDescriptorBufferBindings` min 3 (`chapters/limits.adoc:7375-7377`, sourced).
Our renderer binds at most 2 descriptor buffers (resource, sampler) by design.

### 2.2 vkd3d-proton (question 2)

All files at `https://raw.githubusercontent.com/HansKristian-Work/vkd3d-proton/master/libs/vkd3d/` (sourced).

1. **Heap size.** `d3d12_device_get_max_descriptor_heap_size` (`device.c:9220-9252`): "hard-code descriptor counts to the minimum
   numbers required by D3D12 ... that would change pipeline layouts". For `CBV_SRV_UAV` it returns `VKD3D_MIN_VIEW_DESCRIPTOR_COUNT`
   (`vkd3d_private.h:67`, = `D3D12_MAX_SHADER_VISIBLE_DESCRIPTOR_HEAP_SIZE_TIER_2`, which is 1,000,000 in D3D12; the number is from
   my knowledge of D3D12, not read in this session) except when VK_EXT_descriptor_heap is in use (up to 16,000,000, a different
   extension, not RADV's path here).
2. **Gate for the descriptor buffer path.** `vkd3d_global_descriptor_buffer_init` (`resource.c:11356-11425`): requires
   `descriptorBuffer`, `descriptorBufferPushDescriptors`, `shaderUniformBufferArrayNonUniformIndexing`, no offset buffer. With
   mutable descriptors it computes `required_resource_descriptors = VKD3D_MIN_VIEW_DESCRIPTOR_COUNT + 1` (doubled if typed and raw
   buffers cannot be interleaved) and refuses descriptor buffers if
   `maxResourceDescriptorBufferRange < required_resource_descriptors * mutable_desc_size` ("Small descriptor heap detected, falling
   back to MUTABLE_SINGLE_SET"). RADV reports `UINT32_MAX` there, so the path is taken. Nothing compares with
   `maxPerStageUpdateAfterBind*` or `maxDescriptorSetUpdateAfterBind*` on this path: those checks sit in
   `vkd3d_bindless_state_init_legacy` inside `if (!d3d12_device_uses_descriptor_buffers(device))` (`state.c`, function
   `vkd3d_bindless_state_init_legacy`, first block).
3. **Sets.** `vkd3d_bindless_state_init_legacy` (`state.c`, ~8121-8245): one sampler set (`VK_DESCRIPTOR_TYPE_SAMPLER`), then, when
   `VKD3D_BINDLESS_MUTABLE_TYPE` is on, **one** `VK_DESCRIPTOR_TYPE_MUTABLE_EXT` set flagged
   `UAV | SRV | BUFFER | IMAGE | MUTABLE_TYPED | MUTABLE | CBV(if not split) | MUTABLE_RAW | RAW_SSBO`, and, when
   `VKD3D_BINDLESS_MUTABLE_TYPE_SPLIT_RAW_TYPED` is set, a **second** mutable set for `UAV | SRV | RAW_SSBO | CBV`. The split flag
   is set when mutable types and raw SSBOs are on and `MUTABLE_TYPE_RAW_SSBO` is not (`state.c`, end of
   `vkd3d_bindless_state_get_bindless_flags`, ~7853); `MUTABLE_TYPE_RAW_SSBO` (the single-set hack) is only ever enabled when
   descriptor buffers are not used ("Descriptor buffers do not support SINGLE_SET layout", ~7778). So in descriptor buffer mode the
   resource heap is 2 mutable sets. The comment "Ensure that the descriptor size matches the other set, since we'll be overlaying
   them on the same memory" (same function) states the aliasing.
4. **One binding per set, count = heap size.** `vkd3d_bindless_state_add_binding` (`state.c:7368-7480`): binding index =
   number of extra storage-buffer bindings that come first (0 or 1 or 2 in practice), `descriptorCount =
   d3d12_max_descriptor_count_from_heap_type` (the 1,000,000), `VARIABLE_DESCRIPTOR_COUNT_BIT`, set layout flag
   `DESCRIPTOR_BUFFER_BIT_EXT`, stage `ALL`, and a `VkMutableDescriptorTypeCreateInfoEXT` list.
5. **Shader side.** `vkd3d_bindless_state_find_binding` (`state.c:8328-8361`) returns the same (set, binding) for any request whose
   flags are a subset of the set's flags: a texture SRV, a typed buffer UAV, an image UAV and a CBV all get the same set and
   binding, differing only in the declared SPIR-V type. This is the typed-alias-on-one-binding scheme of option (c) in the task.
6. **Binding.** `d3d12_command_list_update_descriptor_heaps` (`command.c:7936-7946`) calls
   `vkCmdSetDescriptorBufferOffsetsEXT(..., 0, legacy.set_count, legacy.vk_descriptor_buffer_indices, db.vk_offsets)` once for all
   sets; resource sets get buffer index 0, the sampler set buffer index 1 (`state.c` in `add_binding`). Per-set offsets come from
   `heap->descriptor_buffer.offsets[]` (`command.c:14522-14524`), so each set is at an offset the heap decides; aliasing sets share
   the heap memory. Two buffers (resource and sampler) are bound with `vkCmdBindDescriptorBuffersEXT` (`command.c:7886-7910`).
7. **Slot size.** `descriptor_heap` allocation is `cbv_srv_uav_size * descriptor_count` (`resource.c:9296-9298`, plus metadata
   space); on RADV the comment at `state.c` (~8070) says "this is mostly relevant for RADV with 64 byte descriptors".

Result: vkd3d-proton on RADV runs 2 mutable sets of about 1,000,000 descriptors (about 2,000,002 counted per type, well under
8,388,606), 64-byte slots, one resource descriptor buffer and one sampler descriptor buffer. That is the **only** shape of layout I
have a source for working on this driver. It does not exercise the over-limit region at all.

### 2.3 Null descriptors (question 4)

All in Mesa 26.2.7-1 (sourced):

- `radv_physical_device.c:~1221-1223`: `.robustBufferAccess2 = true, .robustImageAccess2 = true, .nullDescriptor = true`
  (the printout showed `nullDescriptor` at line 1223).
- `radv_descriptors.h:47-55` `radv_write_buffer_descriptor`: `if (!va) { memset(dst, 0, RADV_BUFFER_DESC_SIZE); return; }`. This is
  the null uniform or storage buffer descriptor: base address 0 and size 0 in four zero dwords.
- `radv_descriptors.c:159-163` (`radv_GetDescriptorEXT`, texel buffer case): no address gives `memset(pDescriptor, 0, RADV_BUFFER_DESC_SIZE)`.
- `radv_descriptors.h:123-135` `radv_write_image_descriptor`: no view gives `memset(dst, 0, size)` (size 64 for a sampled image on
  this GPU per `layout.rs`, 32 for storage image per the code's constants; the table is in the source).
- `radv_descriptors.h:185-189` `radv_write_sampler_descriptor` always `memcpy`s from the sampler object; `radv_GetDescriptorEXT`
  has no null branch for `VK_DESCRIPTOR_TYPE_SAMPLER` (`radv_descriptors.c:106-109`). The spec requires a valid sampler there.
- Spec (sourced, `chapters/features.adoc`, `nullDescriptor`): "descriptors can be written with a VK_NULL_HANDLE resource or view, which
  are considered valid to access and act as if the descriptor were bound to nothing".

Reading these facts together: a zero slot read as a buffer or image **equals RADV's own null descriptor bytes**, so the behaviour is
the robustness2 null behaviour: loads give zero, stores are dropped, no page fault from the *resource*. What the hardware does with
those bytes is not documented in what I read; I infer it from RADV advertising `nullDescriptor` while writing exactly those bytes
(this is inference from code, not a measurement on this GPU). The Vulkan spec I read says nothing about zero-filled *memory*
being a null descriptor (grep of `descriptorsets.adoc` found no such sentence): that equivalence is a property of RADV's encoding on
this hardware, not of the API. **Guess**: it can change with a Mesa version or a different GPU.

For our system set (research 08 item f): the buffers t255/t254/u253 are zero-filled; read as storage buffer they are the null
buffer; a shader that treats a loaded value as a pointer or stride from it gets zeros, not a fault. Writes to u253 are dropped
(consistent with the research 08 remark "shader that reads them gets zeros").

### 2.4 GPU reset (question 5)

Measured on this machine:

    $ cat /sys/module/amdgpu/parameters/gpu_recovery   ->  -1
    $ cat /sys/module/amdgpu/parameters/lockup_timeout ->  (empty line; module default)
    $ cat /sys/module/amdgpu/parameters/debug_mask     ->  0
    $ cat /sys/module/amdgpu/parameters/reset_method   ->  -1
    $ ls -l /sys/module/amdgpu/parameters/gpu_recovery ->  -r--r--r-- 1 root root
    $ cat /sys/class/drm/card1/device/device           ->  0x73bf
    $ cat .../ip_discovery/die/0/MP1/0/{major,minor,revision} -> 11, 0, 7

Sourced (kernel master, `https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/plain/drivers/gpu/drm/amd/amdgpu/<file>`;
the running kernel is 7.2.15, which I did not read, so differences are unmeasured):

- `amdgpu_device.c:4928-4969` `amdgpu_device_should_recover_gpu`: with `gpu_recovery == -1` (auto) recovery is **on** for every ASIC
  except SI, some CIK APUs, Carrizo, Stoney, Cyan Skillfish. The kernel doc text for the parameter ("auto, disabled except SRIOV",
  `https://docs.kernel.org/gpu/amdgpu/module-parameters.html`) disagrees with that code; I follow the code.
- `amdgpu_job.c`, `amdgpu_job_timedout` (~lines 90-190): order is core dump, soft recovery (`amdgpu_ring_soft_recovery`, requires
  `ring->funcs->soft_recovery`), then "attempt a per ring reset" (`ring->funcs->reset`, per-queue), then IP-block soft reset, then
  `amdgpu_device_gpu_recover` (full reset) if `amdgpu_device_should_recover_gpu`.
- `gfx_v10_0.c`: `grep -c soft_recovery` = 0 (no soft recovery callback on gfx10); `.reset = gfx_v10_0_reset_kgq` (line 9878, graphics
  ring) and `.reset = gfx_v10_0_reset_kcq` (line 9918, compute ring); `AMDGPU_RESET_TYPE_PER_QUEUE` is advertised unless
  `adev->debug_disable_gpu_ring_reset` (lines 4961-4968).
- `nv.c:427-458` `nv_asic_reset_method`: MP1 11.0.7, 11.0.11, 11.0.12, 11.0.13 return `AMD_RESET_METHOD_MODE1`. MP1 11.0.7 is what
  this card reports (measured above), so a full reset on this machine is MODE1 (read in code, not observed on this GPU).
- `amdgpu_device.c:2590-2620` `amdgpu_device_check_vram_lost`: for LEGACY, LINK, BACO and MODE1 resets "the VRAM is always assumed
  to be lost". The full reset therefore loses VRAM for every process; every process's contexts see it (userspace queries
  `amdgpu_cs_query_reset_state2`; the RADV side of that is not read, guess: Mesa reports `VK_ERROR_DEVICE_LOST` to each process).
  What the compositor then does is **guess**: unmeasured, depends on the compositor's reset handling.
- Parameters, `https://docs.kernel.org/gpu/amdgpu/module-parameters.html`: `lockup_timeout` ("[GFX,Compute,SDMA,Video] in ms,
  default 2000 for all queues, negative means infinity"), `gpu_recovery`, `debug_mask` (0x4 "Disable GPU soft recovery, always do a full reset",
  0x40 "Disable ring resets"), `vm_fault_stop` (default 0, no stop). I did not find an interface to select the reset type per
  process or per context.
- Mesa side, `https://docs.mesa3d.org/envvars.html`, `RADV_DEBUG`: `hang` "enable GPU hangs detection and dump a report to
  $HOME/radv_dumps_<pid>_<time> if a GPU hang is detected" (with `noumr` to skip UMR dumps), `syncshaders`, `fullsync`
  (synchronise after every draw or dispatch, which narrows the faulting dispatch), `dumpibs`, `pso_history`, `allbos`. Nothing there prevents a
  reset, and I read nothing that makes one process's hang non-fatal for others.
- This boot's kernel log shows no amdgpu reset or timeout lines (`journalctl -k | grep amdgpu ... reset|timeout|page fault` printed only
  the three VRAM lines, measured). The earlier "PERMISSION_FAULTS: 3" run in research 07 is from another boot or not in this journal; I did not look further.

## 3. What this means for tessera

### 3.1 Findings against research 08

- The "Error: pipeline layout with 7 mutable heap sets ... the driver enforces the descriptor limit" outcome in research 08 section 5
  is not an outcome RADV can produce from its own code (read: no limit compare in create). If `vkCreatePipelineLayout` fails it will
  be from the validation layer or host memory, not the limit. The unmeasured "RADV's behaviour at 8.7 M descriptors" is
  narrowed to: it will not be refused at creation (read in code, Mesa 26.2.7; local 26.2.5 not read).
- The limit is nevertheless a spec violation (VUID `-pSetLayouts-03036` family). A spec-clean renderer should stay under it. Also
  the 3.9 % excess is entirely caused by having 7 sets of the same heap.
- The page fault in research 08 stands as measured there (address inside the 1,245,184-slot region past the 1,048,576-slot buffer). This document gives no new evidence on it.

### 3.2 Recommended layout

**Option (b): one mutable heap set for all resource types (sets 0, 1, 3, 4, 5, 6, 7 collapse to one), keep the sampler set.**

- Layout: set A: binding 0 = `VK_DESCRIPTOR_TYPE_MUTABLE_EXT`, `descriptorCount = 1,245,184`, mutable list = the six types now in
  use, stride 64. Counts: 1,245,184 against each affected limit (15 % of 8,388,606). Memory: 79,691,776 bytes, the same as one of the
  seven aliased sets today, so the host buffer does not grow.
- Same shape as vkd3d-proton's typed set, which is the only source-backed working reference on RADV (2.2 point 5).
- Sampler set (set 2): unchanged; separate descriptor buffer, as in vkd3d-proton.
- What the SPIR-V producer must change (read-in-code):
  - `Layout::map_heap` (`crates/tessera-shaders/src/layout.rs`, the function after `fn system`) must return the same
    `Place::Heap { set, binding: 0, declared }` for SRV texture, SRV typed, UAV texture, UAV typed, CBV, SRV raw and UAV raw; only
    `declared` differs, as now.
  - The constants `SET_SRV_TEXTURE` ... `SET_UAV_RAW` (`layout.rs`, the block starting `pub const SET_SRV_TEXTURE: u32 = 0;`) lose
    meaning; `SET_COUNT` and the numbers of sets 8 and 9 shift (or keep gaps, which costs nothing as sets are bound by index).
    `Layout::VERSION` must be bumped (it is part of every SPIR-V cache key).
  - `Usage::heap_sets` (`spirv.rs:26,41`, bit mask by set number) and its consumers (`compiled.rs:164,195`, the serialisation test at
    `compiled.rs:343`, `examples/coverage.rs:56`, `tests/gpu.rs:122`, `tests/backend.rs:21`, `pipelines.rs:631`) need a new
    meaning (one bit, or a mask of declared kinds). Tests `heap_sets_are_distinct_per_type` must be rewritten.
  - The renderer side (`device.rs:396` `size(Layout::SET_SRV_TEXTURE)`, `descriptors.rs`, `lists.rs:790` `bind_descriptors`) creates
    one heap set layout instead of seven and sets one offset for it.
  - The translator (dxil-spirv) is asked to give several resource kinds the same (set, binding). vkd3d-proton does this with
    dxil-spirv (2.2 point 5), so upstream tests it; whether the vendored copy in this repo does is **unmeasured**.
  - SRV raw and UAV raw would be two storage-buffer variables on one binding. The SPIR-V spec section the Vulkan spec points to
    (`interfaces.adoc:1727-1740`) says same-binding variables of the same descriptor type are allowed and need `Aliased`
    decorations to avoid hazards; whether dxil-spirv emits them is **unmeasured**.
- Residual risk (unmeasured): the Vulkan wording at `interfaces.adoc:1735-1738` says a shader whose same-binding variable has an
  unsupported type for "the relevant bound descriptor" may only run if that variable is not statically used. For a mutable binding
  where each slot has a different active type, the wording about which type is "bound" is not something I could resolve from the text I
  read. vkd3d-proton relies on it on RADV (sourced). Treat as working in practice, not proved by the spec text.

**Fallback (a'): six aliased sets** by merging SRV raw and UAV raw into one storage-buffer set. 6 x 1,245,184 = 7,471,104 under
8,388,606. Minimal SPIR-V change (one `map_heap` arm and two constants) and every remaining set is as today. It keeps the untested
multi-set aliasing of six sets (layout.rs "Not tested" item: "That several sets alias one memory region with different descriptor
types was not exercised"); no source shows that working on RADV beyond two sets.

**Not recommended: (a) as is (7 sets, 8,716,288).** RADV does not check (read in code), the validation layer will, nothing
sourced runs this shape.

**Not useful for the limit: (c) unsized runtime arrays.** A variable-count binding counts its full `descriptorCount` toward the
limits (spec, `descriptorsets.adoc` ~810-816), and the layout's `descriptorCount` is what is counted whether the SPIR-V array is
unsized or not (`layout.rs` already says "runtime array"). The saving only comes from fewer sets (option b). Lowering
`descriptorCount` below the highest index a shader uses would trade a validation message for out-of-range descriptor reads (guess:
whether RADV clamps an array index to the layout's count is not read; I did not find a clamp in the files I read).

### 3.3 Null descriptors for the system set

Writing real null descriptors into those three bindings (`vkGetDescriptorEXT` with null address) would give the same bytes RADV
already treats as null (16 zero bytes), so no change in behaviour on this driver, but it is the spec-defined way. For the heap's unused slots the same holds for buffers and
images; for **sampler** slots write a real default sampler descriptor rather than leaving zeros (RADV has no null sampler; the zero
case is unmeasured).

### 3.4 Running the next GPU test with less risk

- Keep defaults (`gpu_recovery=-1`): in the kernel master I read, a hung compute or graphics queue on this ASIC is first handled by a
  per-queue reset, and only a failed per-queue reset leads to the MODE1 reset that loses VRAM for all processes. Whether kernel 7.2.15
  does the same is unmeasured; run `uname -r` against the source tag before relying on it.
- Do not set `debug_mask` 0x40 (disable ring resets) or 0x4: both push towards the full reset.
- `amdgpu.gpu_recovery=0` would turn a hang into a hung GPU until reboot; it does not protect the compositor. Needs root and a
  reboot (parameters are `-r--r--r--`).
- No source I found gives per-process isolation on a single GPU. A TTY, a different user or a different session does not change the
  device; only a second GPU (not present: `/sys/class/drm` lists one card, `card1`) would. This statement about "not
  isolated" is derived from the VRAM-lost code above; the compositor's reaction is unmeasured.
- User-space aids, no root: `RADV_DEBUG=hang` (report in `$HOME/radv_dumps_*`; note it writes under `$HOME`, which is outside the
  repo, so the asset policy is not affected), `RADV_DEBUG=syncshaders,fullsync` to narrow which dispatch faults, and the Vulkan
  validation layer for the CPU-side checks of the layout limits (guess: whether it checks descriptor-buffer array indices at run time).
  Keep the test to one dispatch (`TESSERA_MAX_DRAWS=1`, as research 08 section 5 already plans).
- Needs root: reading `/sys/kernel/debug/dri/*` (amdgpu debugfs, not tried), changing kernel parameters.

### 3.5 What remains unmeasured

1. Whether `vkCreatePipelineLayout` succeeds on this machine with 7 x 1,245,184 (read in code only, Mesa 26.2.7 not 26.2.5).
2. Whether a pipeline layout of 6 aliased mutable sets, or of 1, works at run time with shaders reading the set (layout.rs: only set 7
   was read in tests).
3. The numbers `vulkaninfo` would print (`maxResourceDescriptorBufferRange`, address space sizes): read from source, not run.
4. What the hardware returns for a read of a zero image descriptor, a zero buffer descriptor and a zero sampler descriptor on this
   Navi21 (RADV's code writes these bytes for null; no run).
5. What a shader's descriptor read does when the index lies outside the descriptor buffer (page fault: measured once in research 08,
   not isolated).
6. Whether the vendored dxil-spirv accepts the same (set, binding) for different resource kinds and emits `Aliased` for the two
   storage-buffer variables.
7. Whether kernel 7.2.15 contains the per-queue ring reset code for gfx10 that I read in master, and which reset path this machine takes on a
   shader hang.
8. What the compositor does when VRAM is lost.
9. Whether the number 1,000,000 for D3D12's tier-2 heap size is exactly `VKD3D_MIN_VIEW_DESCRIPTOR_COUNT` (macro name read, value from memory).
10. Whether Mesa's `RADV_DEBUG=hang` changes the reset path (only its report was read).
