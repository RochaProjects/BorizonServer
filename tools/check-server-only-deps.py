#!/usr/bin/env python3
"""Guard normal/build dependencies of the dedicated horizon-engine target."""
from __future__ import annotations

import subprocess
import sys

FORBIDDEN_EXACT = {
    "ash",
    "audio",
    "bevy",
    "client",
    "cpal",
    "egui",
    "glow",
    "glutin",
    "gpu",
    "gilrs",
    "iced",
    "input",
    "launcher",
    "render",
    "renderer",
    "rodio",
    "sdl2",
    "ui",
    "vulkano",
    "wgpu",
    "winit",
}
FORBIDDEN_PREFIXES = (
    "horizon-audio",
    "horizon-client",
    "horizon-gpu",
    "horizon-input",
    "horizon-launcher",
    "horizon-render",
    "horizon-ui",
    "ash-",
    "bevy-",
    "bevy_",
    "cpal-",
    "egui-",
    "gilrs-",
    "glow-",
    "glutin-",
    "iced-",
    "rodio-",
    "sdl2-",
    "vulkano-",
    "wgpu-",
    "winit-",
)


def is_forbidden(name: str) -> bool:
    normalized = name.lower()
    return normalized in FORBIDDEN_EXACT or normalized.startswith(FORBIDDEN_PREFIXES)


def self_test() -> None:
    # Keep package matching exact/prefix-based: `ash` must not match `xxhash-rust`.
    allowed = ("horizon-world", "xxhash-rust", "hashbrown", "serde_json")
    blocked = (
        "horizon-client",
        "horizon-client-render",
        "wgpu-core",
        "winit",
        "ash",
        "rodio",
        "renderer",
    )
    if any(is_forbidden(name) for name in allowed):
        raise AssertionError("server-only dependency matcher rejected an allowed fixture")
    if not all(is_forbidden(name) for name in blocked):
        raise AssertionError("server-only dependency matcher missed a forbidden fixture")


def main() -> int:
    self_test()
    command = [
        "cargo",
        "+stable",
        "tree",
        "--locked",
        "-p",
        "horizon-engine",
        "--edges",
        "normal,build",
        "--all-features",
        "--target",
        "all",
        "--prefix",
        "none",
    ]
    try:
        result = subprocess.run(command, check=True, capture_output=True, text=True)
    except FileNotFoundError as error:
        print(f"error: required tool is unavailable: {error}", file=sys.stderr)
        return 2
    except subprocess.CalledProcessError as error:
        sys.stderr.write(error.stderr or "")
        print(f"error: {' '.join(command)} failed with {error.returncode}", file=sys.stderr)
        return error.returncode or 2

    packages: set[str] = set()
    for line in result.stdout.splitlines():
        value = line.strip()
        if " v" not in value:
            continue
        name = value.split(" v", 1)[0].strip()
        if name:
            packages.add(name)

    if "horizon-engine" not in packages:
        print("error: cargo tree output did not contain horizon-engine", file=sys.stderr)
        return 2

    forbidden = sorted(name for name in packages if is_forbidden(name))
    if forbidden:
        print("server-only dependency gate failed; forbidden packages found:", file=sys.stderr)
        for name in forbidden:
            print(f"  - {name}", file=sys.stderr)
        return 1

    print(
        "server-only dependency gate passed: "
        f"{len(packages)} exact package names checked across normal/build edges, "
        "all features and all targets"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
