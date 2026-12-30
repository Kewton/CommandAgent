#!/usr/bin/env python3
"""Render a cast recorded by record_cli_demo.py into an animated GIF.

The bytes are replayed through a VT100 emulator (pyte); every frame is drawn
with Pillow and assembled with ffmpeg. Idle gaps longer than --max-gap seconds
are shortened so the GIF stays watchable, but no frame content is edited.
"""

from __future__ import annotations

import argparse
import base64
import json
import math
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unicodedata
from pathlib import Path
from typing import Any

pyte = None
Image = None
ImageDraw = None
ImageFont = None

ANSI_SEQUENCE = re.compile(
    r"\x1b\[[0-9;?]*[ -/]*[@-~]"
    r"|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"
    r"|\x1b[()][A-Z0-9]"
    r"|\x1b[=>]"
    r"|\x1b[@-_]"
)
DEFAULT_FALLBACK_FONTS = (
    "/System/Library/Fonts/Apple Braille.ttf",
    "/System/Library/Fonts/Apple Symbols.ttf",
)


class MissingGlyphError(Exception):
    def __init__(self, char: str) -> None:
        self.char = char
        super().__init__(char)


def strip_terminal_codes(text: str) -> str:
    return ANSI_SEQUENCE.sub("", text)


def plain_event_text(data: bytes) -> str:
    return strip_terminal_codes(data.decode("utf-8", errors="replace"))


def screen_text(screen) -> str:
    return strip_terminal_codes("\n".join(screen.display))


def split_after_line_feed(data: bytes) -> list[bytes]:
    chunks: list[bytes] = []
    start = 0
    while True:
        position = data.find(b"\n", start)
        if position == -1:
            break
        chunks.append(data[start : position + 1])
        start = position + 1
    if start < len(data):
        chunks.append(data[start:])
    return chunks


def parse_hold_specs(items: list[str] | None) -> list[tuple[str, float]]:
    specs: list[tuple[str, float]] = []
    for item in items or []:
        if "=" not in item:
            raise ValueError(f"expected TEXT=SECONDS, got {item!r}")
        text, seconds_text = item.rsplit("=", 1)
        if not text:
            raise ValueError(f"empty hold text in {item!r}")
        try:
            seconds = float(seconds_text)
        except ValueError as error:
            raise ValueError(f"invalid seconds in {item!r}") from error
        if not math.isfinite(seconds) or seconds < 0:
            raise ValueError(f"seconds must be a non-negative number in {item!r}")
        specs.append((text, seconds))
    return specs


def load_render_dependencies() -> None:
    global pyte, Image, ImageDraw, ImageFont
    import pyte as pyte_module
    from PIL import Image as image_module
    from PIL import ImageDraw as draw_module
    from PIL import ImageFont as font_module

    pyte = pyte_module
    Image = image_module
    ImageDraw = draw_module
    ImageFont = font_module


def cast_refusal(cast: dict) -> str | None:
    if cast.get("complete") is False:
        return "cast is incomplete (complete: false); refusing to render"
    return None


def update_pacing_changes(
    metadata: dict,
    args: argparse.Namespace,
    time_lapse_at: float | None,
    slow_range: tuple[float, float] | None = None,
    hold_ranges: list[tuple[float, float] | None] | None = None,
) -> None:
    existing = metadata.get("pacing_changes")
    changes = (
        [
            item
            for item in existing
            if not (isinstance(item, dict) and item.get("by") == "render_cli_demo.py")
        ]
        if isinstance(existing, list)
        else []
    )
    changes.append(
        {
            "by": "render_cli_demo.py",
            "kind": "idle_gap_cap",
            "max_gap_seconds": args.max_gap,
            "min_frame_seconds": args.min_frame,
            "fps": args.fps,
            "tail_hold_seconds": args.tail_hold,
        }
    )
    if args.fast_after:
        changes.append(
            {
                "by": "render_cli_demo.py",
                "kind": "speed_change",
                "after_text": args.fast_after,
                "speed": args.speed,
                "switched_at_seconds": time_lapse_at,
            }
        )
    slow_from = getattr(args, "slow_from", None)
    if slow_from:
        start, end = slow_range if slow_range is not None else (None, None)
        changes.append(
            {
                "by": "render_cli_demo.py",
                "kind": "slow_from",
                "text": slow_from,
                "seconds": getattr(args, "line_seconds", 0.25),
                "from_seconds": start,
                "to_seconds": end,
            }
        )
    hold_specs = parse_hold_specs(getattr(args, "hold_at", None))
    ranges = hold_ranges if hold_ranges is not None else [None] * len(hold_specs)
    for index, (text, seconds) in enumerate(hold_specs):
        start, end = ranges[index] if index < len(ranges) and ranges[index] else (None, None)
        changes.append(
            {
                "by": "render_cli_demo.py",
                "kind": "hold_at",
                "text": text,
                "seconds": seconds,
                "from_seconds": start,
                "to_seconds": end,
            }
        )
    metadata["pacing_changes"] = changes


def replay_warnings(
    snapshots: list[tuple[str, str, float | None]],
    fast_after: str | None,
    fast_after_seen: bool,
    slow_from: str | None = None,
    slow_from_seen: bool = True,
    missing_holds: list[str] | None = None,
) -> list[str]:
    warnings = [
        f"snapshot not written: {text}={path}"
        for text, path, seen_at in snapshots
        if seen_at != float("inf")
    ]
    if fast_after and not fast_after_seen:
        warnings.append(f"fast-after text never appeared: {fast_after}")
    if slow_from and not slow_from_seen:
        warnings.append(f"slow-from text never appeared: {slow_from}")
    for text in missing_holds or []:
        warnings.append(f"hold-at text never appeared: {text}")
    return warnings

PALETTE = {
    "default": None,
    "black": "#1f2430",
    "red": "#f28779",
    "green": "#a6e3a1",
    "brown": "#f9e2af",
    "yellow": "#f9e2af",
    "blue": "#89b4fa",
    "magenta": "#f5c2e7",
    "cyan": "#94e2d5",
    "white": "#e6e9ef",
    "brightblack": "#6c7086",
    "brightred": "#f38ba8",
    "brightgreen": "#b5f0b0",
    "brightbrown": "#fae8b8",
    "brightyellow": "#fae8b8",
    "brightblue": "#a3c5ff",
    "brightmagenta": "#f8d3ee",
    "brightcyan": "#aeeee3",
    "brightwhite": "#ffffff",
}
BACKGROUND = "#0f1117"
FOREGROUND = "#d9dee8"
CHROME = "#181b23"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cast", required=True)
    parser.add_argument("--out", required=True, help="output .gif path")
    parser.add_argument(
        "--metadata",
        help="recording metadata JSON to update (default: <cast>.metadata.json)",
    )
    parser.add_argument("--poster", help="optional PNG of the final frame")
    parser.add_argument(
        "--snapshot",
        action="append",
        default=[],
        metavar="TEXT=PATH",
        help="also save a PNG of the screen shortly after TEXT first appears on it",
    )
    parser.add_argument("--snapshot-delay", type=float, default=1.0)
    parser.add_argument(
        "--fast-after",
        metavar="TEXT",
        help="once TEXT is on screen, play the rest at --speed (time-lapse of the run)",
    )
    parser.add_argument("--speed", type=float, default=1.0)
    parser.add_argument(
        "--slow-from",
        metavar="TEXT",
        help="from the event that holds TEXT on, reveal output line by line",
    )
    parser.add_argument(
        "--line-seconds",
        type=float,
        default=0.25,
        help="seconds each slow-from line is shown before the next line",
    )
    parser.add_argument(
        "--hold-at",
        action="append",
        default=[],
        metavar="TEXT=SECONDS",
        help="when TEXT is on screen, hold that screen for SECONDS (repeatable)",
    )
    parser.add_argument("--font-size", type=int, default=15)
    parser.add_argument("--max-gap", type=float, default=1.5)
    parser.add_argument("--min-frame", type=float, default=0.08)
    parser.add_argument("--fps", type=int, default=10)
    parser.add_argument("--title", default="commandagent — real terminal recording")
    parser.add_argument("--tail-hold", type=float, default=4.0)
    parser.add_argument("--mono-font", default="/System/Library/Fonts/Menlo.ttc")
    parser.add_argument(
        "--cjk-font", default="/System/Library/Fonts/ヒラギノ角ゴシック W4.ttc"
    )
    parser.add_argument(
        "--fallback-font",
        action="append",
        default=[],
        help="additional font tried after mono and cjk for a missing glyph (repeatable)",
    )
    return parser.parse_args()


def color(value: str, fallback: str | None) -> str | None:
    if value in PALETTE:
        return PALETTE[value] if PALETTE[value] is not None else fallback
    if len(value) == 6:
        return f"#{value}"
    return fallback


def is_wide(char: str) -> bool:
    return unicodedata.east_asian_width(char) in ("W", "F")


def needs_cjk_font(char: str) -> bool:
    code = ord(char)
    return code > 0x2E7F and not (0xFF61 <= code <= 0xFF9F)


class Renderer:
    def __init__(self, cols: int, rows: int, args: argparse.Namespace) -> None:
        self.cols = cols
        self.rows = rows
        self.font = ImageFont.truetype(args.mono_font, args.font_size, index=0)
        self.bold = ImageFont.truetype(args.mono_font, args.font_size, index=1)
        self.cjk = ImageFont.truetype(args.cjk_font, args.font_size)
        fallback_paths = getattr(args, "fallback_font", None) or DEFAULT_FALLBACK_FONTS
        fallbacks = []
        for path in fallback_paths:
            try:
                fallbacks.append(ImageFont.truetype(path, args.font_size))
            except OSError:
                continue
        candidates = [self.font, self.cjk, *fallbacks]
        bold_candidates = [self.bold, *candidates]
        self._regular_candidates = [
            (font, self._missing_mask(font)) for font in candidates
        ]
        self._bold_candidates = [
            (font, self._missing_mask(font)) for font in bold_candidates
        ]
        self._font_cache: dict[tuple[str, bool], Any] = {}
        ascent, descent = self.font.getmetrics()
        self.cell_w = round(self.font.getlength("M"))
        self.cell_h = ascent + descent + 2
        self.pad = 18
        self.chrome_h = 34
        self.width = self.cols * self.cell_w + self.pad * 2
        self.height = self.rows * self.cell_h + self.pad * 2 + self.chrome_h
        self.title = args.title

    @staticmethod
    def _missing_mask(font) -> tuple[tuple[int, int], bytes]:
        mask = font.getmask("\U0010FFFF")
        return (mask.size, bytes(mask))

    def _choose_font(self, char: str, bold: bool):
        key = (char, bold)
        cached = self._font_cache.get(key)
        if cached is not None:
            return cached
        candidates = self._bold_candidates if bold else self._regular_candidates
        for font, missing in candidates:
            mask = font.getmask(char)
            if (mask.size, bytes(mask)) != missing:
                self._font_cache[key] = font
                return font
        raise MissingGlyphError(char)

    def draw(self, screen: pyte.Screen) -> Image.Image:
        image = Image.new("RGB", (self.width, self.height), BACKGROUND)
        canvas = ImageDraw.Draw(image)
        canvas.rectangle([0, 0, self.width, self.chrome_h], fill=CHROME)
        for index, dot in enumerate(("#ff5f57", "#febc2e", "#28c840")):
            x = 14 + index * 20
            canvas.ellipse([x, 11, x + 12, 23], fill=dot)
        title_x = 82.0
        for title_char in self.title:
            title_font = self._choose_font(title_char, False)
            canvas.text((title_x, 9), title_char, font=title_font, fill="#9aa3b5")
            title_x += title_font.getlength(title_char)
        top = self.chrome_h + self.pad
        for row in range(self.rows):
            line = screen.buffer[row]
            col = 0
            while col < self.cols:
                cell = line[col]
                char = cell.data or " "
                if cell.data == "":
                    col += 1
                    continue
                wide = is_wide(char)
                span = 2 if wide else 1
                x0 = self.pad + col * self.cell_w
                y0 = top + row * self.cell_h
                fg = color(cell.fg, FOREGROUND)
                bg = color(cell.bg, None)
                if cell.reverse:
                    fg, bg = (bg or BACKGROUND), (fg or FOREGROUND)
                if bg:
                    canvas.rectangle(
                        [x0, y0, x0 + self.cell_w * span, y0 + self.cell_h], fill=bg
                    )
                if char.strip():
                    font = self._choose_font(char, bool(cell.bold))
                    canvas.text((x0, y0 + 1), char, font=font, fill=fg or FOREGROUND)
                    if cell.underscore:
                        canvas.line(
                            [
                                x0,
                                y0 + self.cell_h - 2,
                                x0 + self.cell_w * span,
                                y0 + self.cell_h - 2,
                            ],
                            fill=fg or FOREGROUND,
                        )
                col += span
        if not screen.cursor.hidden:
            cx = self.pad + screen.cursor.x * self.cell_w
            cy = top + screen.cursor.y * self.cell_h
            canvas.rectangle(
                [cx, cy + 2, cx + self.cell_w, cy + self.cell_h - 1],
                outline="#c6d0f5",
                fill="#3b4261",
            )
            cell = screen.buffer[screen.cursor.y][screen.cursor.x]
            if cell.data and cell.data.strip():
                font = self._choose_font(cell.data, bool(cell.bold))
                canvas.text((cx, cy + 1), cell.data, font=font, fill="#ffffff")
        return image


def main() -> int:
    args = parse_args()
    cast = json.loads(Path(args.cast).read_text(encoding="utf-8"))
    refusal = cast_refusal(cast)
    if refusal is not None:
        print(refusal, file=sys.stderr)
        return 1
    load_render_dependencies()
    cols, rows = cast["cols"], cast["rows"]
    screen = pyte.Screen(cols, rows)
    stream = pyte.ByteStream(screen)
    renderer = Renderer(cols, rows, args)

    snapshots = [
        (text, path, None)
        for text, path in (item.split("=", 1) for item in args.snapshot)
    ]
    try:
        hold_specs = parse_hold_specs(args.hold_at)
    except ValueError as error:
        print(f"invalid --hold-at: {error}", file=sys.stderr)
        return 2
    if not math.isfinite(args.line_seconds) or args.line_seconds <= 0:
        print("--line-seconds must be a positive number", file=sys.stderr)
        return 2
    hold_states = [
        {
            "text": text,
            "seconds": seconds,
            "done": False,
            "from_seconds": None,
            "to_seconds": None,
        }
        for text, seconds in hold_specs
    ]
    frames: list[tuple[Image.Image, float]] = []
    last_capture_time = 0.0
    pending: Image.Image | None = None
    clock = 0.0
    previous_t = 0.0
    fast = False
    fast_after_seen = False
    slow_seen = False
    slow_range: tuple[float, float] | None = None
    time_lapse_at: float | None = None

    def capture(force: bool = False) -> None:
        nonlocal pending, last_capture_time
        if pending is None:
            pending = renderer.draw(screen)
            last_capture_time = clock
            return
        elapsed = clock - last_capture_time
        if not force and elapsed < args.min_frame:
            return
        frames.append((pending, max(elapsed, args.min_frame)))
        pending = renderer.draw(screen)
        last_capture_time = clock

    def note_fast_after() -> None:
        nonlocal fast, fast_after_seen, time_lapse_at
        if (
            args.fast_after
            and not fast
            and not fast_after_seen
            and args.fast_after in screen_text(screen)
        ):
            fast_after_seen = True
            if not slow_seen:
                fast = True
                time_lapse_at = clock
                print(f"time-lapse x{args.speed} from {clock:.1f}s")

    def apply_holds() -> None:
        nonlocal clock
        if not hold_states:
            return
        visible = screen_text(screen)
        for hold in hold_states:
            if hold["done"] or hold["text"] not in visible:
                continue
            hold["done"] = True
            start = clock
            clock += hold["seconds"]
            hold["from_seconds"] = start
            hold["to_seconds"] = clock
            print(f"hold {hold['seconds']:.1f}s at {start:.1f}s: {hold['text']}")

    def check_snapshots() -> None:
        if not snapshots:
            return
        visible = screen_text(screen)
        for index, (text, path, seen_at) in enumerate(snapshots):
            if seen_at is None and text in visible:
                snapshots[index] = (text, path, clock)
            elif seen_at is not None and clock - seen_at >= args.snapshot_delay:
                renderer.draw(screen).save(path, optimize=True)
                print(f"snapshot {path} at {clock:.1f}s")
                snapshots[index] = (text, path, float("inf"))

    try:
        for t, payload in cast["events"]:
            gap = min(max(t - previous_t, 0.0), args.max_gap)
            if fast:
                gap /= args.speed
            previous_t = t
            clock += gap
            data = base64.b64decode(payload)
            if (
                args.slow_from
                and not slow_seen
                and args.slow_from in plain_event_text(data)
            ):
                slow_seen = True
                fast = False
                slow_started_at = clock
                for chunk in split_after_line_feed(data):
                    stream.feed(chunk)
                    capture(force=True)
                    note_fast_after()
                    check_snapshots()
                    clock += args.line_seconds
                    apply_holds()
                slow_range = (slow_started_at, clock)
                print(
                    f"slow lines {args.line_seconds:.2f}s from "
                    f"{slow_started_at:.1f}s to {clock:.1f}s: {args.slow_from}"
                )
                continue
            stream.feed(data)
            note_fast_after()
            capture()
            apply_holds()
            check_snapshots()
    except MissingGlyphError as error:
        print(
            f"no font has a glyph for U+{ord(error.char):04X}",
            file=sys.stderr,
        )
        return 1
    warnings = replay_warnings(
        snapshots,
        args.fast_after,
        fast_after_seen,
        slow_from=args.slow_from,
        slow_from_seen=slow_seen,
        missing_holds=[hold["text"] for hold in hold_states if not hold["done"]],
    )
    if warnings:
        for warning in warnings:
            print(warning, file=sys.stderr)
        return 1
    if pending is not None:
        try:
            final_image = renderer.draw(screen)
            if final_image.tobytes() != pending.tobytes():
                pending = final_image
        except MissingGlyphError as error:
            print(
                f"no font has a glyph for U+{ord(error.char):04X}",
                file=sys.stderr,
            )
            return 1
        frames.append((pending, args.tail_hold))

    # merge identical consecutive frames
    merged: list[tuple[Image.Image, float]] = []
    for image, duration in frames:
        if merged and merged[-1][0].tobytes() == image.tobytes():
            merged[-1] = (merged[-1][0], merged[-1][1] + duration)
        else:
            merged.append((image, duration))
    merged[-1] = (merged[-1][0], max(merged[-1][1], args.tail_hold))

    ffmpeg = shutil.which("ffmpeg")
    if ffmpeg is None:
        print("ffmpeg is required", file=sys.stderr)
        return 1
    with tempfile.TemporaryDirectory() as directory:
        manifest = []
        for index, (image, duration) in enumerate(merged):
            path = os.path.join(directory, f"f{index:05d}.png")
            image.save(path, optimize=False)
            manifest.append(f"file '{path}'\nduration {duration:.3f}")
        manifest.append(f"file '{path}'")
        concat = os.path.join(directory, "frames.txt")
        Path(concat).write_text("\n".join(manifest) + "\n", encoding="utf-8")
        filters = (
            f"fps={args.fps},split[a][b];[a]palettegen=max_colors=96:stats_mode=diff[p];"
            "[b][p]paletteuse=dither=bayer:bayer_scale=4:diff_mode=rectangle"
        )
        subprocess.run(
            [
                ffmpeg,
                "-y",
                "-loglevel",
                "error",
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
                concat,
                "-vf",
                filters,
                "-loop",
                "0",
                args.out,
            ],
            check=True,
        )
        if args.poster:
            merged[-1][0].save(args.poster, optimize=True)
    metadata_path = Path(args.metadata or f"{args.cast}.metadata.json")
    metadata_path.parent.mkdir(parents=True, exist_ok=True)
    if metadata_path.is_file():
        metadata = json.loads(metadata_path.read_text(encoding="utf-8"))
    else:
        metadata = {
            "schema_version": "commandagent.demo.recording/v1",
            "kind": "cli",
            "pacing_changes": [],
        }
    hold_ranges = [
        (hold["from_seconds"], hold["to_seconds"]) if hold["done"] else None
        for hold in hold_states
    ]
    update_pacing_changes(
        metadata,
        args,
        time_lapse_at,
        slow_range=slow_range,
        hold_ranges=hold_ranges,
    )
    metadata_path.write_text(
        json.dumps(metadata, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    total = sum(duration for _, duration in merged)
    print(
        f"wrote {args.out}: {len(merged)} frames, {total:.1f}s, {os.path.getsize(args.out) / 1024:.0f} KiB"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
