#!/usr/bin/env python3
"""Render docs/assets/demo-mutation-loop.gif and demo-mutation-preview.png from demo logs."""

from __future__ import annotations

import argparse
import re
import shutil
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

WIDTH, HEIGHT = 960, 540
HEADER_HEIGHT, FOOTER_HEIGHT = 56, 42
PAD_X, PAD_Y = 32, 28
CONTENT_WIDTH = WIDTH - PAD_X * 2

BG, SURFACE, BORDER = "#11161d", "#18202a", "#2d3846"
TEXT, MUTED = "#e6edf3", "#9fb0c3"
PASS, FAIL, AMBER = "#3fb950", "#ff7b72", "#e3b341"

FONT_CANDIDATES = (
    "/System/Library/Fonts/Menlo.ttc",
    "/System/Library/Fonts/SFNSMono.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
)
FFMPEG_FALLBACK = "/opt/homebrew/bin/ffmpeg"


@dataclass(frozen=True)
class Line:
    text: str
    color: str = TEXT
    size: str = "body"


@dataclass(frozen=True)
class SceneStyle:
    step_index: int
    accent: str
    source_label: str
    meta_label: str


@dataclass(frozen=True)
class SceneFrame:
    step_index: int
    accent: str
    source_label: str
    meta_label: str
    lines: list[Line]
    duration_s: float
    status_text: str | None = None
    status_color: str = MUTED
    tab_pos: float | None = None
    cursor_line: int | None = None


@dataclass(frozen=True)
class FontSet:
    header: ImageFont.ImageFont | ImageFont.FreeTypeFont
    body: ImageFont.ImageFont | ImageFont.FreeTypeFont
    small: ImageFont.ImageFont | ImageFont.FreeTypeFont
    bold: ImageFont.ImageFont | ImageFont.FreeTypeFont


@dataclass(frozen=True)
class DemoData:
    model_meta: str
    step1_cmd: str
    step1_exit: str
    step1_tests: list[str]
    step1_result: str
    step1_diff: list[str]
    step2_cmd: str
    step2_exit: str
    step2_stderr: list[str]
    mutant_count: int
    step3_cmd: str
    step3_exit: str
    step3_diff: list[str]
    step3_result: str


def load_fonts() -> FontSet:
    for candidate in FONT_CANDIDATES:
        path = Path(candidate)
        if not path.is_file():
            continue
        bold_idx = 1 if path.suffix == ".ttc" else 0
        try:
            bold = ImageFont.truetype(str(path), 16, index=bold_idx)
        except OSError:
            bold = ImageFont.truetype(str(path), 16)
        return FontSet(
            header=ImageFont.truetype(str(path), 12),
            body=ImageFont.truetype(str(path), 15),
            small=ImageFont.truetype(str(path), 13),
            bold=bold,
        )
    fb = ImageFont.load_default()
    return FontSet(header=fb, body=fb, small=fb, bold=fb)


def require_file(path: Path) -> str:
    if not path.is_file():
        raise FileNotFoundError(f"missing required log file: {path}")
    return path.read_text(encoding="utf-8")


def extract_field(text: str, prefix: str) -> str:
    for line in text.splitlines():
        if line.startswith(prefix):
            return line[len(prefix) :].strip()
    raise ValueError(f"missing field {prefix!r} in log")


def extract_section(text: str, start: str, ends: tuple[str, ...]) -> list[str]:
    lines = text.splitlines()
    try:
        idx = lines.index(start) + 1
    except ValueError as exc:
        raise ValueError(f"missing section {start!r}") from exc
    out: list[str] = []
    for line in lines[idx:]:
        if line in ends:
            break
        out.append(line)
    return out


def parse_added_asserts(diff_lines: list[str], skip_first: int = 0) -> list[str]:
    pairs: list[str] = []
    for line in diff_lines:
        if not line.startswith("+") or line.startswith("+++"):
            continue
        raw = line[1:].strip()
        if raw.startswith("fn "):
            pairs.append(f"+ {raw}")
        elif raw.startswith("assert_eq!"):
            pairs.append(f"+     {raw}")
    return pairs[skip_first * 2 :]


def find_result_line(lines: list[str]) -> str:
    for line in lines:
        if line.startswith("test result:"):
            match = re.match(r"^(test result: ok\. \d+ passed; \d+ failed)", line)
            return match.group(1) if match else line
    raise ValueError("missing cargo test result line")


def parse_demo_data(logs_dir: Path) -> DemoData:
    without_log = require_file(logs_dir / "without-hookah.log")
    caught_log = require_file(logs_dir / "with-hookah-caught.log")
    fixed_log = require_file(logs_dir / "with-hookah-fixed.log")
    agent_log = require_file(logs_dir / "agent-session.log")

    s1_out = extract_section(without_log, "--- stdout", ("--- stderr",))
    s2_err = [ln for ln in extract_section(caught_log, "--- stderr", ()) if ln.strip()]
    diff_a = extract_section(agent_log, "--- git diff (after Pass A)", ("--- cargo test (after Pass A)",))
    diff_b = extract_section(agent_log, "--- git diff (after Pass B)", ("--- cargo test (after Pass B)",))
    test_b = extract_section(
        agent_log,
        "--- cargo test (after Pass B)",
        ("--- hookah hook claude (Stop payload, after fix)",),
    )
    meta = " | ".join(extract_field(agent_log, k) for k in ("agent_cli:", "model:", "hookah:"))
    return DemoData(
        model_meta=meta,
        step1_cmd=extract_field(without_log, "command:"),
        step1_exit=extract_field(without_log, "exit:"),
        step1_tests=[ln for ln in s1_out if ln.startswith("test tests::")],
        step1_result=find_result_line(s1_out),
        step1_diff=parse_added_asserts(diff_a),
        step2_cmd=extract_field(caught_log, "command:"),
        step2_exit=extract_field(caught_log, "exit:"),
        step2_stderr=s2_err,
        mutant_count=sum("[mutation] mutant survived:" in ln for ln in s2_err),
        step3_cmd=extract_field(fixed_log, "command:"),
        step3_exit=extract_field(fixed_log, "exit:"),
        step3_diff=parse_added_asserts(diff_b, skip_first=1),
        step3_result=find_result_line(test_b),
    )


def typing_frames(
    style: SceneStyle,
    intro: str,
    cmd: str,
    chunk: int,
    from_tab: int | None = None,
) -> list[SceneFrame]:
    frames: list[SceneFrame] = []
    if from_tab is not None:
        for frac in (0.35, 0.72):
            pos = from_tab + (style.step_index - from_tab) * frac
            frames.append(SceneFrame(style.step_index, style.accent, style.source_label, style.meta_label, [Line(intro, AMBER, "small"), Line("$ ", TEXT, "bold")], 0.08, tab_pos=pos, cursor_line=1))
    positions = list(range(chunk, len(cmd), chunk)) + [len(cmd)]
    for pos in positions:
        lines = [Line(intro, AMBER, "small"), Line(f"$ {cmd[:pos]}", TEXT, "bold")]
        frames.append(SceneFrame(style.step_index, style.accent, style.source_label, style.meta_label, lines, 0.09, cursor_line=1))
    frames.append(SceneFrame(style.step_index, style.accent, style.source_label, style.meta_label, [Line(intro, AMBER, "small"), Line(f"$ {cmd}", TEXT, "bold")], 0.16))
    return frames


def reveal_frames(
    style: SceneStyle,
    base: list[Line],
    incoming: list[Line],
    step_dt: float = 0.14,
) -> list[SceneFrame]:
    frames: list[SceneFrame] = []
    shown = list(base)
    for line in incoming:
        shown.append(line)
        if not line.text:
            continue
        frames.append(SceneFrame(style.step_index, style.accent, style.source_label, style.meta_label, list(shown), step_dt))
    return frames


def scene_without_hookah(data: DemoData) -> list[SceneFrame]:
    style = SceneStyle(0, AMBER, "samples/demo/logs/without-hookah.log + agent-session.log", data.model_meta)
    intro = "Pass A: agent edits tests with no Stop hook"
    cmd_head = [Line(intro, AMBER, "small"), Line(f"$ {data.step1_cmd}", TEXT, "bold")]
    body = [
        Line("", TEXT, "small"),
        Line("Added in src/lib.rs (Pass A diff):", MUTED, "small"),
        *[Line(ln, TEXT, "small") for ln in data.step1_diff],
        Line("", TEXT, "small"),
        *[Line(ln, TEXT, "body") for ln in data.step1_tests],
        Line("", TEXT, "small"),
        Line(data.step1_result, PASS, "bold"),
        Line("No mutation check ran. Boundary gaps stayed invisible.", MUTED, "small"),
    ]
    status = f"exit: {data.step1_exit}  PASS (weak test, no mutation check)"
    return (
        typing_frames(style, intro, data.step1_cmd, chunk=2)
        + reveal_frames(style, cmd_head, body, step_dt=0.14)
        + [SceneFrame(0, AMBER, style.source_label, data.model_meta, cmd_head + body, 2.8, status, AMBER)]
    )


def scene_caught(data: DemoData) -> list[SceneFrame]:
    style = SceneStyle(1, FAIL, "samples/demo/logs/with-hookah-caught.log", data.model_meta)
    intro = "Pass B: Hookah Stop hook runs on the exact same Pass A diff"
    cmd_head = [Line(intro, AMBER, "small"), Line(f"$ {data.step2_cmd}", TEXT, "bold")]
    typing = typing_frames(style, intro, data.step2_cmd, chunk=3, from_tab=0)
    progress = [
        SceneFrame(1, FAIL, style.source_label, data.model_meta, cmd_head + [Line("", TEXT, "small"), Line(f"Checking scoped mutants on src/lib.rs{dots}", MUTED, "body")], 0.22)
        for dots in (".", "..", "...")
    ]
    body = [
        Line("", TEXT, "small"),
        Line("--- stderr", MUTED, "small"),
        *[Line(ln, FAIL, "body") for ln in data.step2_stderr],
        Line("", TEXT, "small"),
        Line("Hook exits 2 and sends compact findings back to the agent.", MUTED, "small"),
    ]
    status = f"exit: {data.step2_exit}  BLOCKED ({data.mutant_count} mutants survived)"
    final = SceneFrame(1, FAIL, style.source_label, data.model_meta, cmd_head + body, 3.2, status, FAIL)
    return typing + progress + reveal_frames(style, cmd_head, body, step_dt=0.16) + [final]


def scene_fixed(data: DemoData) -> list[SceneFrame]:
    style = SceneStyle(2, PASS, "samples/demo/logs/with-hookah-fixed.log + agent-session.log", data.model_meta)
    intro = "Pass B fix: agent adds boundary tests from Stop stderr"
    cmd_head = [Line(intro, AMBER, "small"), Line(f"$ {data.step3_cmd}", TEXT, "bold")]
    body = [
        Line("", TEXT, "small"),
        Line("New tests added in src/lib.rs (Pass B diff):", MUTED, "small"),
        *[Line(ln, TEXT, "small") for ln in data.step3_diff],
        Line("", TEXT, "small"),
        Line(f"cargo test: {data.step3_result}", PASS, "body"),
        Line(f"--- stderr: (empty)   exit: {data.step3_exit}", PASS, "bold"),
    ]
    status = f"exit: {data.step3_exit}  PASS (all mutants killed)"
    return (
        typing_frames(style, intro, data.step3_cmd, chunk=4, from_tab=1)
        + reveal_frames(style, cmd_head, body, step_dt=0.13)
        + [SceneFrame(2, PASS, style.source_label, data.model_meta, cmd_head + body, 3.0, status, PASS)]
    )


def fit_text(draw: ImageDraw.ImageDraw, text: str, font: ImageFont.ImageFont | ImageFont.FreeTypeFont, max_w: int) -> str:
    if draw.textlength(text, font=font) <= max_w:
        return text
    while text and draw.textlength(text + "...", font=font) > max_w:
        text = text[:-1]
    return text + "..."


def draw_chrome(draw: ImageDraw.ImageDraw, fonts: FontSet, data: DemoData, frame: SceneFrame) -> None:
    labels = (
        "1/3 Without Hookah: cargo test",
        f"2/3 Stop Hook: {data.mutant_count} mutants survived",
        f"3/3 Fixed Tests: hookah exit {data.step3_exit}",
    )
    draw.rectangle((0, 0, WIDTH - 1, HEADER_HEIGHT), fill=SURFACE)
    draw.line((0, HEADER_HEIGHT, WIDTH, HEADER_HEIGHT), fill=BORDER, width=1)
    col_w = WIDTH // 3
    for idx, label in enumerate(labels):
        x0, x1 = idx * col_w, WIDTH if idx == 2 else (idx + 1) * col_w
        if idx > 0:
            draw.line((x0, 12, x0, HEADER_HEIGHT - 12), fill=BORDER, width=1)
        fitted = fit_text(draw, label, fonts.header, x1 - x0 - 20)
        tx = x0 + (x1 - x0 - draw.textlength(fitted, font=fonts.header)) / 2
        draw.text((tx, 21), fitted, fill=TEXT if idx == frame.step_index else MUTED, font=fonts.header)

    tab_pos = float(frame.step_index) if frame.tab_pos is None else frame.tab_pos
    ux0 = int(tab_pos * col_w) + 1
    draw.rectangle((ux0, HEADER_HEIGHT - 3, ux0 + col_w - 2, HEADER_HEIGHT), fill=frame.accent)

    top = HEIGHT - FOOTER_HEIGHT
    draw.rectangle((0, top, WIDTH - 1, HEIGHT - 1), fill=SURFACE)
    draw.line((0, top, WIDTH, top), fill=BORDER, width=1)
    left = fit_text(draw, frame.source_label, fonts.header, WIDTH // 2 + 60)
    right = fit_text(draw, frame.meta_label, fonts.header, WIDTH // 2 - 60)
    draw.text((PAD_X, top + 14), left, fill=MUTED, font=fonts.header)
    draw.text((WIDTH - PAD_X - draw.textlength(right, font=fonts.header), top + 14), right, fill=MUTED, font=fonts.header)
    draw.rectangle((0, 0, WIDTH - 1, HEIGHT - 1), outline=BORDER, width=1)


def render_frame(frame: SceneFrame, fonts: FontSet, data: DemoData) -> Image.Image:
    image = Image.new("RGB", (WIDTH, HEIGHT), BG)
    draw = ImageDraw.Draw(image)
    draw_chrome(draw, fonts, data, frame)
    font_map = {"bold": (fonts.bold, 30), "small": (fonts.small, 24), "body": (fonts.body, 28)}

    y = HEADER_HEIGHT + PAD_Y
    limit = HEIGHT - FOOTER_HEIGHT - (60 if frame.status_text else 18)
    for idx, line in enumerate(frame.lines):
        font, step = font_map[line.size]
        if not line.text:
            y += step // 2
            continue
        if y + step > limit:
            break
        fitted = fit_text(draw, line.text, font, CONTENT_WIDTH - (14 if idx == frame.cursor_line else 0))
        draw.text((PAD_X, y), fitted, fill=line.color, font=font)
        if idx == frame.cursor_line:
            cx = PAD_X + draw.textlength(fitted, font=font) + 2
            draw.rectangle((cx, y + 3, cx + 9, y + 21), fill=TEXT)
        y += step

    if frame.status_text:
        sy = HEIGHT - FOOTER_HEIGHT - 46
        draw.line((PAD_X, sy - 12, WIDTH - PAD_X, sy - 12), fill=BORDER, width=1)
        draw.text((PAD_X, sy), fit_text(draw, frame.status_text, fonts.bold, CONTENT_WIDTH), fill=frame.status_color, font=fonts.bold)
    return image


def encode_gif(frames: list[tuple[Path, float]], output: Path) -> None:
    ffmpeg_bin = FFMPEG_FALLBACK if Path(FFMPEG_FALLBACK).is_file() else shutil.which("ffmpeg")
    if not ffmpeg_bin:
        raise FileNotFoundError("ffmpeg not found")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False, encoding="utf-8") as concat:
        concat_path = Path(concat.name)
        for path, duration in frames:
            concat.write(f"file '{path.as_posix()}'\nduration {duration:.3f}\n")
        # ffmpeg concat demuxer ignores the final duration unless the last file repeats.
        concat.write(f"file '{frames[-1][0].as_posix()}'\n")
    try:
        vf = "split[s0][s1];[s0]palettegen=max_colors=64:stats_mode=diff[p];[s1][p]paletteuse=dither=none"
        cmd = [ffmpeg_bin, "-y", "-v", "error", "-f", "concat", "-safe", "0", "-i", str(concat_path), "-vf", vf, "-loop", "0", str(output)]
        subprocess.run(cmd, check=True)
    finally:
        concat_path.unlink(missing_ok=True)


def main() -> int:
    repo = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--logs-dir", type=Path, default=repo / "samples" / "demo" / "logs")
    parser.add_argument("--output", type=Path, default=repo / "docs" / "assets" / "demo-mutation-loop.gif")
    parser.add_argument("--preview-output", type=Path, default=repo / "docs" / "assets" / "demo-mutation-preview.png")
    args = parser.parse_args()

    data = parse_demo_data(args.logs_dir)
    fonts = load_fonts()
    caught_frames = scene_caught(data)
    scenes = scene_without_hookah(data) + caught_frames + scene_fixed(data)

    args.preview_output.parent.mkdir(parents=True, exist_ok=True)
    render_frame(caught_frames[-1], fonts, data).save(args.preview_output)

    with tempfile.TemporaryDirectory() as tmp:
        files: list[tuple[Path, float]] = []
        for idx, scene in enumerate(scenes):
            png = Path(tmp) / f"frame-{idx:03d}.png"
            render_frame(scene, fonts, data).save(png)
            files.append((png, scene.duration_s))
        encode_gif(files, args.output)

    total_s = sum(s.duration_s for s in scenes)
    gif_kb = args.output.stat().st_size / 1024
    png_kb = args.preview_output.stat().st_size / 1024
    print(f"rendered {args.preview_output} ({WIDTH}x{HEIGHT}, {png_kb:.1f} KB)")
    print(f"rendered {args.output} ({WIDTH}x{HEIGHT}, {len(scenes)} frames, {total_s:.2f}s, {gif_kb:.1f} KB)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
