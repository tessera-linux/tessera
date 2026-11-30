"""Capture analysis for the headless qrenderdoc launcher."""
import csv
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import traceback


def idle_gate():
    while True:
        result = subprocess.run(
            ["pgrep", "-f", r"(diag|release)/victory.exe run"],
            capture_output=True, text=True,
        )
        if result.returncode == 1:
            return
        result.check_returncode()
        print("Waiting for game PID(s)", result.stdout.splitlines())
        time.sleep(30)


def write_json(path, data):
    with path.open("x") as stream:
        json.dump(data, stream, indent=2)
        stream.write("\n")


def resource_id(rid):
    return int(str(rid).rsplit("::", 1)[-1])


def field(node, name):
    if node is None:
        return None
    return node.FindChild(name) or node.FindChildRecursively(name)


def command_buffer(chunk):
    for name in ("commandBuffer", "CommandBuffer", "cmdBuffer"):
        node = field(chunk, name)
        if node is not None:
            return resource_id(node.AsResourceId())
    return None


def dimensions(node, convert):
    width, height = field(node, "width"), field(node, "height")
    if width is None or height is None:
        return ""
    return "x".join(str(abs(convert(v))) for v in (width, height))


def read_actions(rd, controller, out):
    structured = controller.GetStructuredFile()
    chunks = structured.chunks
    resources = {resource_id(r.resourceId): r.name for r in controller.GetResources()}
    textures = {
        resource_id(t.resourceId): [t.width, t.height, t.depth, t.mips, t.arraysize]
        for t in controller.GetTextures()
    }
    action_flags = rd.ActionFlags
    kinds = (
        (action_flags.MeshDispatch, "draw"), (action_flags.Drawcall, "draw"),
        (action_flags.Dispatch, "dispatch"), (action_flags.Copy, "copy"),
        (action_flags.Resolve, "resolve"), (action_flags.Clear, "clear"),
        (action_flags.Present, "present"),
    )
    binds, viewports, areas = {}, {}, {}
    used = set()
    submits = {}
    fields = ["eid", "parent", "kind", "flags", "api", "marker", "pipeline", "src", "dst",
              "color", "depth", "viewport", "render_area", "queue", "chunk"]
    with (out / "actions.csv").open("x", newline="") as stream:
        writer = csv.DictWriter(stream, fields)
        writer.writeheader()

        def walk(actions, parent, inherited_queue):
            for action in actions:
                flags = action.flags
                kind = next((name for flag, name in kinds if flags & flag), "other")
                marker = action.customName if flags & (action_flags.PushMarker | action_flags.SetMarker) else ""
                events = [e for e in action.events if 0 <= e.chunkIndex < len(chunks)]
                last_chunk = chunks[events[-1].chunkIndex] if events else None
                api = last_chunk.name if last_chunk is not None else ""
                queue = inherited_queue
                for event in events:
                    chunk = chunks[event.chunkIndex]
                    name = chunk.name
                    if name.startswith("vkQueueSubmit"):
                        queue_node = field(chunk, "queue") or field(chunk, "Queue")
                        if queue_node is not None:
                            queue = resource_id(queue_node.AsResourceId())
                        submits[event.eventId] = {"queue": queue, "api": name}
                    elif name.startswith(("vkBeginCommandBuffer", "vkCmdSetViewport",
                                          "vkCmdBeginRenderPass", "vkCmdBeginRendering",
                                          "vkCmdBindPipeline")):
                        buf = command_buffer(chunk)
                        if buf is None:
                            continue
                        if name == "vkBeginCommandBuffer":
                            for point in (0, 1):
                                binds.pop((buf, point), None)
                            viewports.pop(buf, None)
                            areas.pop(buf, None)
                        elif name.startswith("vkCmdSetViewport"):
                            views = field(chunk, "pViewports")
                            if views is not None and views.NumChildren():
                                viewports[buf] = dimensions(views.GetChild(0), lambda n: n.AsFloat())
                        elif name.startswith(("vkCmdBeginRenderPass", "vkCmdBeginRendering")):
                            areas[buf] = dimensions(field(field(chunk, "renderArea"), "extent"),
                                                    lambda n: n.AsInt())
                        elif name == "vkCmdBindPipeline":
                            point, pipeline = field(chunk, "pipelineBindPoint"), field(chunk, "pipeline")
                            if point is not None and pipeline is not None:
                                binds[buf, point.AsInt()] = resource_id(pipeline.AsResourceId())
                buf = command_buffer(last_chunk) if kind in ("draw", "dispatch") else None
                pipe = binds.get((buf, int(kind == "dispatch")), 0)
                src, dst = resource_id(action.copySource), resource_id(action.copyDestination)
                color = [rid for rid in map(resource_id, action.outputs) if rid]
                depth = resource_id(action.depthOut)
                used.update((src, dst, depth, pipe, *color))
                writer.writerow(dict(
                    eid=action.eventId, parent=parent, kind=kind, flags=int(flags), api=api,
                    marker=marker, pipeline=pipe, src=src, dst=dst, color=" ".join(map(str, color)),
                    depth=depth, viewport=viewports.get(buf, ""), render_area=areas.get(buf, ""),
                    queue=queue, chunk=events[-1].chunkIndex if events else "",
                ))
                walk(action.children, action.eventId, queue)

        walk(controller.GetRootActions(), 0, None)

    write_json(out / "resources.json", {
        r: [resources.get(r, ""), textures.get(r)] for r in sorted(used) if r
    })
    write_json(out / "flags.json", {
        name: int(getattr(action_flags, name))
        for name in dir(action_flags)
        if name[:1].isupper() and isinstance(getattr(action_flags, name), int)
    })
    return submits


def capture_writer(path):
    with path.open("rb") as stream:
        stream.seek(16)
        version = re.match(rb"[0-9]+\.[0-9]+", stream.read(16))
    return version[0].decode() if version else None


def main(out):
    import renderdoc as rd

    capture = Path(os.environ["RDC_FILE"])
    runs = int(os.environ["RDC_RUNS"])
    metadata = {"capture": capture.name, "capture_writer": capture_writer(capture),
                "replay_version": rd.GetVersionString(), "runs": []}
    print("Capture writer", metadata["capture_writer"], "replay version", metadata["replay_version"])
    print("RenderDoc log", rd.GetLogFile())
    cap = rd.OpenCaptureFile()
    ctl = None
    try:
        status = cap.OpenFile(str(capture), "", None)
        print("OpenFile", status)
        if not status.OK():
            raise RuntimeError(str(status))
        opts = rd.ReplayOptions()
        idle_gate()
        status, ctl = cap.OpenCapture(opts, None)
        print("OpenCapture", status)
        if not status.OK():
            raise RuntimeError(str(status))
        api = ctl.GetAPIProperties()
        if api.degraded:
            raise RuntimeError("RenderDoc reported degraded replay")
        metadata["api"] = str(api.pipelineType)
        metadata["optimisation"] = str(opts.optimisation)
        metadata["available_gpus"] = [
            {"name": gpu.name, "device_id": gpu.deviceID, "driver": gpu.driver}
            for gpu in cap.GetAvailableGPUs()
        ]
        counter = rd.GPUCounter.EventGPUDuration
        if counter in ctl.EnumerateCounters():
            desc = ctl.DescribeCounter(counter)
            if desc.unit != rd.CounterUnit.Seconds or desc.resultType != rd.CompType.Float or desc.resultByteWidth != 8:
                raise RuntimeError("Unexpected EventGPUDuration representation")
            metadata["counter"] = {"name": desc.name, "unit": "seconds", "type": "double"}
            for run in range(1, runs + 1):
                idle_gate()
                start = time.monotonic()
                rows = ctl.FetchCounters([counter])
                elapsed = time.monotonic() - start
                status = ctl.GetFatalErrorStatus()
                if not status.OK():
                    raise RuntimeError(str(status))
                if not rows:
                    raise RuntimeError(f"Run {run} returned no GPU counter values")
                with (out / f"run-{run}.csv").open("x", newline="") as stream:
                    writer = csv.writer(stream)
                    writer.writerow(("eid", "seconds"))
                    for row in rows:
                        writer.writerow((row.eventId, row.value.d))
                valid = sum(math.isfinite(row.value.d) and row.value.d >= 0 for row in rows)
                metadata["runs"].append({"run": run, "rows": len(rows), "valid_rows": valid,
                                         "fetch_wall_seconds": elapsed})
                print("run", run, "rows", len(rows), "fetch wall s", round(elapsed, 3))
        elif runs:
            raise RuntimeError("EventGPUDuration absent from EnumerateCounters")
        metadata["submits"] = read_actions(rd, ctl, out)
    finally:
        if ctl is not None:
            ctl.Shutdown()
        cap.Shutdown()
    write_json(out / "metadata.json", metadata)
    print("Complete")


if __name__ == "__main__":
    out = Path(os.environ["RDC_OUT"])
    with (out / "progress.txt").open("x", buffering=1) as stream:
        sys.stdout = sys.stderr = stream
        try:
            main(out)
        except BaseException:
            traceback.print_exc(file=stream)
            stream.flush()
            os._exit(1)
        stream.flush()
        os._exit(0)
