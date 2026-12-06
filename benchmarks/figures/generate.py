#!/usr/bin/env python3
"""Generate SVG benchmark charts and architecture diagrams for yolowzstd 0.3.1."""

from __future__ import annotations

from html import escape
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "docs" / "figures"

FONT_SANS = "-apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif"
FONT_MONO = "ui-monospace, SFMono-Regular, 'SF Mono', Menlo, Consolas, monospace"

BG = "#f8fafc"
CARD = "#ffffff"
CARD_ALT = "#f1f5f9"
BORDER = "#e2e8f0"
TEXT = "#0f172a"
SUB = "#475569"
MUTED = "#64748b"

NAVY = "#0f172a"
NAVY_2 = "#1e293b"
INDIGO = "#4f46e5"
INDIGO_SOFT = "#eef2ff"
INDIGO_BORDER = "#c7d2fe"
TEAL = "#0d9488"
TEAL_SOFT = "#f0fdfa"
TEAL_BORDER = "#99f6e4"
BLUE = "#0284c7"
BLUE_SOFT = "#f0f9ff"
BLUE_BORDER = "#bae6fd"
AMBER = "#d97706"
AMBER_SOFT = "#fffbeb"
AMBER_BORDER = "#fde68a"
EMERALD = "#059669"
EMERALD_SOFT = "#ecfdf5"
EMERALD_BORDER = "#a7f3d0"
SLATE_BAR = "#94a3b8"


def svg_doc(width: int, height: int, body: list[str]) -> str:
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" '
        f'width="100%" role="img">\n'
        "  <defs>\n"
        '    <linearGradient id="headerGrad" x1="0" y1="0" x2="1" y2="0">\n'
        f'      <stop offset="0%" stop-color="{NAVY}"/>\n'
        f'      <stop offset="60%" stop-color="{NAVY_2}"/>\n'
        '      <stop offset="100%" stop-color="#312e81"/>\n'
        "    </linearGradient>\n"
        '    <linearGradient id="primaryGrad" x1="0" y1="0" x2="1" y2="0">\n'
        '      <stop offset="0%" stop-color="#4338ca"/>\n'
        '      <stop offset="100%" stop-color="#6366f1"/>\n'
        "    </linearGradient>\n"
        '    <linearGradient id="tealGrad" x1="0" y1="0" x2="1" y2="0">\n'
        '      <stop offset="0%" stop-color="#0f766e"/>\n'
        '      <stop offset="100%" stop-color="#14b8a6"/>\n'
        "    </linearGradient>\n"
        '    <linearGradient id="blueGrad" x1="0" y1="0" x2="1" y2="0">\n'
        '      <stop offset="0%" stop-color="#0369a1"/>\n'
        '      <stop offset="100%" stop-color="#0ea5e9"/>\n'
        "    </linearGradient>\n"
        '    <filter id="cardShadow" x="-4%" y="-4%" width="108%" height="112%">\n'
        '      <feDropShadow dx="0" dy="2" stdDeviation="3" flood-color="#0f172a" flood-opacity="0.05"/>\n'
        "    </filter>\n"
        '    <marker id="arrow" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse">\n'
        f'      <path d="M 0 1.5 L 8 5 L 0 8.5 z" fill="{INDIGO}"/>\n'
        "    </marker>\n"
        "  </defs>\n"
        "  <style>\n"
        f"    .title {{ font: 700 18.5px {FONT_SANS}; fill: #ffffff; letter-spacing: -0.2px; }}\n"
        f"    .subtitle {{ font: 400 12px {FONT_SANS}; fill: #cbd5e1; }}\n"
        f"    .panel-title {{ font: 700 14.5px {FONT_SANS}; fill: {TEXT}; }}\n"
        f"    .panel-sub {{ font: 400 11.5px {FONT_SANS}; fill: {MUTED}; }}\n"
        f"    .sec-title {{ font: 700 10.5px {FONT_SANS}; fill: {SUB}; letter-spacing: 0.25px; }}\n"
        f"    .label {{ font: 500 11.5px {FONT_SANS}; fill: {SUB}; }}\n"
        f"    .label-hi {{ font: 700 12px {FONT_SANS}; fill: {TEXT}; }}\n"
        f"    .val {{ font: 500 11px {FONT_MONO}; fill: {SUB}; }}\n"
        f"    .val-hi {{ font: 700 11.5px {FONT_MONO}; fill: {INDIGO}; }}\n"
        f"    .val-teal {{ font: 700 11.5px {FONT_MONO}; fill: {TEAL}; }}\n"
        f"    .val-blue {{ font: 700 11.5px {FONT_MONO}; fill: {BLUE}; }}\n"
        f"    .kpi-num {{ font: 800 22px {FONT_MONO}; letter-spacing: -0.5px; }}\n"
        f"    .kpi-title {{ font: 700 11px {FONT_SANS}; fill: {TEXT}; }}\n"
        f"    .kpi-sub {{ font: 400 10.5px {FONT_SANS}; fill: {MUTED}; }}\n"
        f"    .badge {{ font: 700 10.5px {FONT_MONO}; }}\n"
        f"    .pill-txt {{ font: 700 10px {FONT_MONO}; }}\n"
        f"    .code {{ font: 600 11.5px {FONT_MONO}; fill: {TEXT}; }}\n"
        f"    .note {{ font: 400 10.2px {FONT_SANS}; fill: {SUB}; }}\n"
        f"    .mini-mono {{ font: 500 10.5px {FONT_MONO}; fill: {SUB}; }}\n"
        f"    .mini-mono-hi {{ font: 700 10.5px {FONT_MONO}; fill: {TEXT}; }}\n"
        "  </style>\n"
        f'  <rect width="{width}" height="{height}" rx="14" fill="{BG}" stroke="{BORDER}"/>\n'
        + "\n".join(body)
        + "\n</svg>\n"
    )


def header_band(width: int, title: str, subtitle: str, badge_text: str) -> list[str]:
    bw = max(len(badge_text) * 7 + 26, 130)
    bx = width - bw - 22
    return [
        f'  <rect x="0" y="0" width="{width}" height="68" rx="14" fill="url(#headerGrad)"/>',
        f'  <rect x="0" y="54" width="{width}" height="14" fill="url(#headerGrad)"/>',
        f'  <text x="26" y="30" class="title">{escape(title)}</text>',
        f'  <text x="26" y="50" class="subtitle">{escape(subtitle)}</text>',
        f'  <rect x="{bx}" y="19" width="{bw}" height="28" rx="14" fill="#1e1b4b" stroke="#6366f1" stroke-width="1"/>',
        f'  <text x="{bx + bw / 2:.1f}" y="37" text-anchor="middle" class="badge" fill="#e0e7ff">{escape(badge_text)}</text>',
    ]


def card_box(x: float, y: float, w: float, h: float, title: str = "", sub: str = "") -> list[str]:
    out = [
        f'  <rect x="{x}" y="{y}" width="{w}" height="{h}" rx="10" fill="{CARD}" stroke="{BORDER}" filter="url(#cardShadow)"/>',
    ]
    if title:
        out.append(f'  <text x="{x + 18}" y="{y + 25}" class="panel-title">{escape(title)}</text>')
    if sub:
        out.append(f'  <text x="{x + 18}" y="{y + 43}" class="panel-sub">{escape(sub)}</text>')
    return out


def make_hero_zstd_bench() -> None:
    width, height = 1040, 514
    body = header_band(
        width,
        "yolowzstd 0.3.1 — Pure-Rust Zstandard Benchmark",
        "i7-10700 · Silesia 211.9 MB (v0.3.0) & 64 B short (v0.3.1) · Zero runtime deps · Pure std",
        "6.78 GB/s Dec · 2.03 GB/s Enc",
    )

    kpis = [
        ("6.78 GB/s", "Parallel Multi-Frame Decode", "5.7× single-thread C · L9 auto", INDIGO, INDIGO_SOFT, INDIGO_BORDER),
        ("2.03 GB/s", "Multi-Core L1 Encode", "1.16× C libzstd peak · 16 threads", TEAL, TEAL_SOFT, TEAL_BORDER),
        ("2.71×–3.02×", "Multi-Core L3 / L9 Encode", "1,069 / 267 MB/s vs C libzstd peak", EMERALD, EMERALD_SOFT, EMERALD_BORDER),
        ("18.35 GB/s", "64 B Short Decode", "7.74× C libzstd · 242 MB/s L3 enc", BLUE, BLUE_SOFT, BLUE_BORDER),
    ]
    kw = (width - 40 - 36) / 4
    for i, (num, t, s, col, _bg, bd) in enumerate(kpis):
        kx = 20 + i * (kw + 12)
        ky = 82
        body.extend([
            f'  <rect x="{kx:.1f}" y="{ky}" width="{kw:.1f}" height="76" rx="10" fill="{CARD}" stroke="{bd}" filter="url(#cardShadow)"/>',
            f'  <rect x="{kx:.1f}" y="{ky}" width="6" height="76" rx="3" fill="{col}"/>',
            f'  <text x="{kx + 18:.1f}" y="{ky + 29}" class="kpi-num" fill="{col}">{escape(num)}</text>',
            f'  <text x="{kx + 18:.1f}" y="{ky + 48}" class="kpi-title">{escape(t)}</text>',
            f'  <text x="{kx + 18:.1f}" y="{ky + 64}" class="kpi-sub">{escape(s)}</text>',
        ])

    # Left panel: Multi-Core Throughput vs C libzstd (Encode L1/L3/L9 + Parallel Decode L1/L3/L9)
    pw = (width - 54) / 2
    py, ph = 172, 308
    body.extend(
        card_box(
            20,
            py,
            pw,
            ph,
            "Multi-Core Throughput vs C libzstd (MB/s ↑)",
            "Silesia 211.9 MB (v0.3.0) · Whole-machine · Higher is better",
        )
    )

    # Encode section (paired bars: yolowzstd peak vs C libzstd peak, linear max 2033.7)
    body.append(f'  <text x="38" y="{py + 64}" class="sec-title">MULTI-CORE ENCODE (PEAK VS C PEAK)</text>')
    body.extend([
        f'  <rect x="358" y="{py + 56}" width="8" height="8" rx="2" fill="{INDIGO}"/>',
        f'  <text x="370" y="{py + 64}" class="kpi-sub">yolowzstd</text>',
        f'  <rect x="434" y="{py + 56}" width="8" height="8" rx="2" fill="{SLATE_BAR}"/>',
        f'  <text x="446" y="{py + 64}" class="kpi-sub">c_libzstd</text>',
    ])

    enc_groups = [
        ("Enc L1", 2033.7, "2,033.7 (16t · 1.16×)", 1754.2, "1,754.2 (C 8t)"),
        ("Enc L3", 1069.1, "1,069.1 (8t · 2.71×)", 393.9, "393.9 (C 8t)"),
        ("Enc L9", 267.4, "267.4 (16t · 3.02×)", 88.4, "88.4 (C 8t)"),
    ]
    bx = 94.0
    bw = 172.0
    for idx, (lvl, yz_val, yz_lbl, c_val, c_lbl) in enumerate(enc_groups):
        gy = py + 72 + idx * 34
        body.append(f'  <rect x="30" y="{gy - 2}" width="{pw - 20:.1f}" height="28" rx="5" fill="{INDIGO_SOFT}" opacity="0.55"/>')
        body.append(f'  <text x="{bx - 10:.1f}" y="{gy + 16}" text-anchor="end" class="label-hi">{escape(lvl)}</text>')
        w1 = max((yz_val / 2033.7) * bw, 7.0)
        w2 = max((c_val / 2033.7) * bw, 5.5)
        body.append(f'  <rect x="{bx:.1f}" y="{gy + 1}" width="{w1:.1f}" height="10" rx="2.5" fill="url(#primaryGrad)"/>')
        body.append(f'  <text x="{bx + w1 + 8:.1f}" y="{gy + 10}" class="val-hi">{escape(yz_lbl)}</text>')
        body.append(f'  <rect x="{bx:.1f}" y="{gy + 14}" width="{w2:.1f}" height="9" rx="2.5" fill="{SLATE_BAR}"/>')
        body.append(f'  <text x="{bx + w2 + 8:.1f}" y="{gy + 22}" class="val" style="font-size:10.5px">{escape(c_lbl)}</text>')

    # Divider
    body.append(f'  <line x1="34" y1="{py + 178}" x2="{20 + pw - 14:.1f}" y2="{py + 178}" stroke="{BORDER}" stroke-width="1"/>')

    # Parallel multi-frame decode section (yolowzstd auto vs C 1t, linear max 6779.2)
    body.append(f'  <text x="38" y="{py + 194}" class="sec-title">PARALLEL MULTI-FRAME DECODE (VS C 1T)</text>')
    body.extend([
        f'  <rect x="358" y="{py + 186}" width="8" height="8" rx="2" fill="{TEAL}"/>',
        f'  <text x="370" y="{py + 194}" class="kpi-sub">yolowzstd</text>',
        f'  <rect x="434" y="{py + 186}" width="8" height="8" rx="2" fill="{SLATE_BAR}"/>',
        f'  <text x="446" y="{py + 194}" class="kpi-sub">c_libzstd</text>',
    ])

    dec_groups = [
        ("Dec L1", 6440.9, "6,440.9 (auto · 5.1×)", 1271.5, "1,271.5 (C 1t)"),
        ("Dec L3", 5482.9, "5,482.9 (auto · 5.0×)", 1099.6, "1,099.6 (C 1t)"),
        ("Dec L9", 6779.2, "6,779.2 (auto · 5.7×)", 1192.3, "1,192.3 (C 1t)"),
    ]
    for idx, (lvl, yz_val, yz_lbl, c_val, c_lbl) in enumerate(dec_groups):
        gy = py + 202 + idx * 34
        body.append(f'  <rect x="30" y="{gy - 2}" width="{pw - 20:.1f}" height="28" rx="5" fill="{TEAL_SOFT}" opacity="0.65"/>')
        body.append(f'  <text x="{bx - 10:.1f}" y="{gy + 16}" text-anchor="end" class="label-hi">{escape(lvl)}</text>')
        w1 = max((yz_val / 6779.2) * bw, 7.0)
        w2 = max((c_val / 6779.2) * bw, 5.5)
        body.append(f'  <rect x="{bx:.1f}" y="{gy + 1}" width="{w1:.1f}" height="10" rx="2.5" fill="url(#tealGrad)"/>')
        body.append(f'  <text x="{bx + w1 + 8:.1f}" y="{gy + 10}" class="val-teal">{escape(yz_lbl)}</text>')
        body.append(f'  <rect x="{bx:.1f}" y="{gy + 14}" width="{w2:.1f}" height="9" rx="2.5" fill="{SLATE_BAR}"/>')
        body.append(f'  <text x="{bx + w2 + 8:.1f}" y="{gy + 22}" class="val" style="font-size:10.5px">{escape(c_lbl)}</text>')

    # Right panel: Single-Core Silesia Decode L3 (all 8 implementations) + 64 B Short Highlight
    rx = 20 + pw + 14
    body.extend(
        card_box(
            rx,
            py,
            pw,
            ph,
            "Single-Core Silesia Decode L3 & 64 B Short (MB/s ↑)",
            "Pinned taskset -c 4 · Silesia L3 (v0.3.0) & 64 B short highlight (v0.3.1)",
        )
    )

    sc_rows = [
        ("c_libzstd", 1356.0, "1,356.0 MB/s", False),
        ("rust-zstd", 1204.2, "1,204.2 MB/s", False),
        ("yolowzstd", 1110.7, "1,110.7 MB/s (81.9% C)", True),
        ("zstd-pure-rs", 1038.7, "1,038.7 MB/s", False),
        ("structured-zstd", 1003.8, "1,003.8 MB/s", False),
        ("zstd-rs", 684.2, "684.2 MB/s", False),
        ("oxiarc-zstd", 368.2, "368.2 MB/s", False),
        ("ruzstd", 305.1, "305.1 MB/s", False),
    ]
    bx2 = rx + 122.0
    bw2 = 176.0
    for idx, (name, val, label, hi) in enumerate(sc_rows):
        ry = py + 58 + idx * 20.5
        if hi:
            body.append(f'  <rect x="{rx + 10:.1f}" y="{ry - 3.5:.1f}" width="{pw - 20:.1f}" height="18.5" rx="4" fill="{TEAL_SOFT}"/>')
        body.append(
            f'  <text x="{bx2 - 10:.1f}" y="{ry + 9.5:.1f}" text-anchor="end" class="{"label-hi" if hi else "label"}" style="font-size:11px">{escape(name)}</text>'
        )
        w = max((val / 1356.0) * bw2, 6.0)
        fill = "url(#tealGrad)" if hi else SLATE_BAR
        body.append(f'  <rect x="{bx2:.1f}" y="{ry:.1f}" width="{w:.1f}" height="11" rx="3" fill="{fill}"/>')
        body.append(
            f'  <text x="{bx2 + w + 8:.1f}" y="{ry + 9.5:.1f}" class="{"val-teal" if hi else "val"}" style="font-size:10.8px">{escape(label)}</text>'
        )

    # 64 B Short Payload highlight box inside right panel (with right-aligned multiplier pills)
    hbox_x = rx + 14.0
    hbox_y = py + 228
    hbox_w = pw - 28.0
    mid_x = hbox_x + hbox_w / 2.0 + 10.0  # slight shift right to give 18,354.8 extra breathing room
    body.extend([
        f'  <rect x="{hbox_x:.1f}" y="{hbox_y}" width="{hbox_w:.1f}" height="68" rx="8" fill="{BLUE_SOFT}" stroke="{BLUE_BORDER}"/>',
        f'  <text x="{hbox_x + 12:.1f}" y="{hbox_y + 18}" class="sec-title" fill="{BLUE}">64 B SHORT PAYLOAD HIGHLIGHT (DICKENS PREFIX · V0.3.1)</text>',
        f'  <line x1="{mid_x:.1f}" y1="{hbox_y + 26}" x2="{mid_x:.1f}" y2="{hbox_y + 60}" stroke="{BLUE_BORDER}" stroke-width="1"/>',
        # Left half: 64 B Decode
        f'  <text x="{hbox_x + 12:.1f}" y="{hbox_y + 40}" class="label-hi" style="font-size:11.5px">Decode</text>',
        f'  <text x="{hbox_x + 62:.1f}" y="{hbox_y + 40}" class="val-teal" style="font-size:12px">18,354.8 MB/s</text>',
        f'  <rect x="{mid_x - 52:.1f}" y="{hbox_y + 28}" width="42" height="16" rx="8" fill="#ccfbf1" stroke="{TEAL_BORDER}"/>',
        f'  <text x="{mid_x - 31:.1f}" y="{hbox_y + 39.5:.1f}" text-anchor="middle" class="pill-txt" fill="{TEAL}">7.74×</text>',
        f'  <text x="{hbox_x + 12:.1f}" y="{hbox_y + 57}" class="kpi-sub">vs C 2,369.9 · rust-zstd 1,852.2</text>',
        # Right half: 64 B L3 Encode
        f'  <text x="{mid_x + 12:.1f}" y="{hbox_y + 40}" class="label-hi" style="font-size:11.5px">L3 Enc</text>',
        f'  <text x="{mid_x + 58:.1f}" y="{hbox_y + 40}" class="val-hi" style="font-size:12px">242.0 MB/s</text>',
        f'  <rect x="{hbox_x + hbox_w - 52:.1f}" y="{hbox_y + 28}" width="42" height="16" rx="8" fill="{INDIGO_SOFT}" stroke="{INDIGO_BORDER}"/>',
        f'  <text x="{hbox_x + hbox_w - 31:.1f}" y="{hbox_y + 39.5:.1f}" text-anchor="middle" class="pill-txt" fill="{INDIGO}">3.77×</text>',
        f'  <text x="{mid_x + 12:.1f}" y="{hbox_y + 57}" class="kpi-sub">vs C 64.2 · rust-zstd 51.7</text>',
    ])

    body.append(
        '  <text x="24" y="499" class="kpi-sub">'
        + escape(
            "Table 1 & 3: v0.3.0 baseline (Silesia 211.9 MB); 64 B short payload: v0.3.1 (taskset -c 4). "
            "Parallel decode compares yolowzstd auto vs C libzstd 1t."
        )
        + "</text>"
    )

    (OUT / "hero-zstd-bench.svg").write_text(svg_doc(width, height, body), encoding="utf-8")


def make_multicore_bench() -> None:
    width, height = 1040, 424
    body = header_band(
        width,
        "yolowzstd — Multi-Core Encode & Parallel Multi-Frame Decode",
        "Silesia 211.9 MB (v0.3.0) · Whole-machine (i7-10700 8C/16T) · Valid concatenated RFC 8878 frames",
        "1.16×–3.04× Enc · 5.0×–5.7× Dec",
    )

    pw = (width - 54) / 2
    py, ph = 84, 306

    # Left panel: Multi-Core Encode Throughput (symmetric 3x3 groups: L1 / L3 / L9)
    body.extend(
        card_box(
            20,
            py,
            pw,
            ph,
            "Multi-Core Encode Throughput (MB/s ↑)",
            "yolowzstd (auto / 8t / 16t) vs C libzstd (zstdmt 8t / 16t) · Linear scale",
        )
    )

    enc_rows = [
        (0, "L1 yolowzstd 16t", 2033.7, "2,033.7 MB/s (1.16× vs C 8t)", "primary"),
        (0, "L1 yolowzstd auto", 1954.6, "1,954.6 MB/s (2.87x)", "blue"),
        (0, "L1 c_libzstd 8t", 1754.2, "1,754.2 (16t: 1,425.1 · 2.89x)", "other"),
        (1, "L3 yolowzstd 8t", 1069.1, "1,069.1 MB/s (2.71× vs C 8t)", "primary"),
        (1, "L3 yolowzstd auto", 960.3, "960.3 MB/s (3.10x)", "blue"),
        (1, "L3 c_libzstd 8t", 393.9, "393.9 (16t: 392.7 · 3.20x)", "other"),
        (2, "L9 yolowzstd 16t", 267.4, "267.4 (3.02× vs 8t / 3.04× vs 16t)", "primary"),
        (2, "L9 yolowzstd auto", 263.1, "263.1 MB/s (3.38x)", "blue"),
        (2, "L9 c_libzstd 8t", 88.4, "88.4 (16t: 88.0 · 3.58x)", "other"),
    ]
    bx = 148.0
    bw = 132.0
    row_y = py + 58
    prev_grp = 0
    for grp, name, val, txt, kind in enc_rows:
        if grp != prev_grp:
            # Center divider cleanly between previous row bottom (row_y - 9) and next highlight top (row_y + 9)
            div_y = row_y + 0.5
            body.append(f'  <line x1="34" y1="{div_y:.1f}" x2="{20 + pw - 14:.1f}" y2="{div_y:.1f}" stroke="{BORDER}" stroke-width="1"/>')
            row_y += 12
            prev_grp = grp
        hi = kind == "primary"
        if hi:
            body.append(f'  <rect x="28" y="{row_y - 3}" width="{pw - 16:.1f}" height="21" rx="4" fill="{INDIGO_SOFT}"/>')
        body.append(
            f'  <text x="{bx - 10:.1f}" y="{row_y + 11}" text-anchor="end" class="{"label-hi" if kind != "other" else "label"}" style="font-size:11.2px">{escape(name)}</text>'
        )
        w = max((val / 2033.7) * bw, 6.0)
        fill = "url(#primaryGrad)" if kind == "primary" else ("url(#blueGrad)" if kind == "blue" else SLATE_BAR)
        cls = "val-hi" if kind == "primary" else ("val-blue" if kind == "blue" else "val")
        body.append(f'  <rect x="{bx:.1f}" y="{row_y + 1}" width="{w:.1f}" height="13" rx="3" fill="{fill}"/>')
        body.append(f'  <text x="{bx + w + 8:.1f}" y="{row_y + 11}" class="{cls}" style="font-size:10.8px">{escape(txt)}</text>')
        row_y += 24

    # Right panel: Parallel Multi-Frame Decode vs Single-Thread C libzstd
    rx = 20 + pw + 14
    body.extend(
        card_box(
            rx,
            py,
            pw,
            ph,
            "Parallel Multi-Frame Decode vs C libzstd 1t (MB/s ↑)",
            "Zero-zeroing parallel decode (auto / 16t) vs sequential 1t C libzstd",
        )
    )

    dec_rows = [
        (0, "L1 yolowzstd auto", 6440.9, "6,440.9 (5.1× · 16t: 6,529.8)", "teal"),
        (0, "L1 c_libzstd 1t", 1271.5, "1,271.5 MB/s (1t baseline)", "other"),
        (1, "L3 yolowzstd auto", 5482.9, "5,482.9 (5.0× · 16t: 5,394.7)", "teal"),
        (1, "L3 c_libzstd 1t", 1099.6, "1,099.6 MB/s (1t baseline)", "other"),
        (2, "L9 yolowzstd auto", 6779.2, "6,779.2 (5.7× · 16t: 6,440.2)", "teal"),
        (2, "L9 c_libzstd 1t", 1192.3, "1,192.3 MB/s (1t baseline)", "other"),
    ]
    bx2 = rx + 142.0
    bw2 = 128.0
    row_y2 = py + 58.0
    prev_grp = 0
    for grp, name, val, txt, kind in dec_rows:
        if grp != prev_grp:
            # Previous bar bottom is row_y2 - 12; next highlight top is row_y2 + 10 -> center at row_y2 - 1
            div_y2 = row_y2 - 1.0
            body.append(f'  <line x1="{rx + 14:.1f}" y1="{div_y2:.1f}" x2="{rx + pw - 14:.1f}" y2="{div_y2:.1f}" stroke="{BORDER}" stroke-width="1"/>')
            row_y2 += 14.0
            prev_grp = grp
        hi = kind == "teal"
        if hi:
            body.append(f'  <rect x="{rx + 8:.1f}" y="{row_y2 - 4:.1f}" width="{pw - 16:.1f}" height="23" rx="5" fill="{TEAL_SOFT}"/>')
        body.append(
            f'  <text x="{bx2 - 10:.1f}" y="{row_y2 + 11.5:.1f}" text-anchor="end" class="{"label-hi" if hi else "label"}" style="font-size:11.2px">{escape(name)}</text>'
        )
        w = max((val / 6779.2) * bw2, 6.0)
        fill = "url(#tealGrad)" if hi else SLATE_BAR
        cls = "val-teal" if hi else "val"
        body.append(f'  <rect x="{bx2:.1f}" y="{row_y2:.1f}" width="{w:.1f}" height="14.5" rx="4" fill="{fill}"/>')
        body.append(f'  <text x="{bx2 + w + 8:.1f}" y="{row_y2 + 11.5:.1f}" class="{cls}" style="font-size:10.8px">{escape(txt)}</text>')
        row_y2 += 26.5

    # Bottom info card inside right panel so both panels align visually
    nbox_y = py + ph - 48
    body.extend([
        f'  <rect x="{rx + 14:.1f}" y="{nbox_y}" width="{pw - 28:.1f}" height="34" rx="7" fill="{BG}" stroke="{BORDER}"/>',
        f'  <text x="{rx + 26:.1f}" y="{nbox_y + 21}" class="kpi-sub">'
        + escape("Parallel decode runs on >= 2 independent frames with validated Frame_Content_Size.")
        + "</text>",
    ])

    body.append(
        '  <text x="24" y="409" class="kpi-sub">'
        + escape(
            "Source: Silesia 211.9 MB (v0.3.0, median of 2 rounds). Ratios (yolowzstd vs C): "
            "L1 2.87x vs 2.89x · L3 3.10x vs 3.20x · L9 3.38x vs 3.58x. L1/L3/L9 8t encode: 1,703.1 / 1,069.1 / 259.2 MB/s."
        )
        + "</text>"
    )

    (OUT / "multicore-bench.svg").write_text(svg_doc(width, height, body), encoding="utf-8")


def make_singlecore_short_bench() -> None:
    width, height = 1040, 536
    body = header_band(
        width,
        "yolowzstd — 64 B Short Payloads & Single-Core Silesia L3",
        "Pinned taskset -c 4 (i7-10700) · Short payloads v0.3.1 (dickens) · Single-core Silesia v0.3.0 (211.9 MB)",
        "7.74× Short Dec · 3.77× Short Enc",
    )

    pw = (width - 54) / 2
    py, ph = 84, 420

    # Left panel: 64 B Short Payload (Decode & L3 Encode) + aligned 1–64 KiB honest summary
    body.extend(
        card_box(
            20,
            py,
            pw,
            ph,
            "64 B Short Payload Throughput (MB/s ↑)",
            "dickens 64 B prefix · Single-core pinned taskset -c 4 (v0.3.1)",
        )
    )

    body.append(f'  <text x="38" y="{py + 64}" class="sec-title">64 B DECODE (MB/s ↑)</text>')
    short_dec = [
        ("yolowzstd", 18354.8, "18,354.8 MB/s (7.74× vs C)", True),
        ("c_libzstd", 2369.9, "2,369.9 MB/s", False),
        ("rust-zstd", 1852.2, "1,852.2 MB/s", False),
        ("structured-zstd", 13.8, "13.8 MB/s", False),
    ]
    bx = 138.0
    bw = 164.0
    for idx, (name, val, txt, hi) in enumerate(short_dec):
        ry = py + 72 + idx * 25.5
        if hi:
            body.append(f'  <rect x="28" y="{ry - 3.5:.1f}" width="{pw - 16:.1f}" height="21" rx="4" fill="{TEAL_SOFT}"/>')
        body.append(
            f'  <text x="{bx - 10:.1f}" y="{ry + 10.5:.1f}" text-anchor="end" class="{"label-hi" if hi else "label"}" style="font-size:11.2px">{escape(name)}</text>'
        )
        w = max((val / 18354.8) * bw, 4.0)
        fill = "url(#tealGrad)" if hi else SLATE_BAR
        body.append(f'  <rect x="{bx:.1f}" y="{ry:.1f}" width="{w:.1f}" height="13.5" rx="3.5" fill="{fill}"/>')
        body.append(
            f'  <text x="{bx + w + 8:.1f}" y="{ry + 10.5:.1f}" class="{"val-teal" if hi else "val"}" style="font-size:10.8px">{escape(txt)}</text>'
        )

    body.append(f'  <line x1="34" y1="{py + 180}" x2="{20 + pw - 14:.1f}" y2="{py + 180}" stroke="{BORDER}" stroke-width="1"/>')
    body.append(f'  <text x="38" y="{py + 196}" class="sec-title">64 B L3 ENCODE (MB/s ↑)</text>')
    short_enc = [
        ("yolowzstd", 242.0, "242.0 MB/s (3.77× vs C)", True),
        ("c_libzstd", 64.2, "64.2 MB/s", False),
        ("rust-zstd", 51.7, "51.7 MB/s", False),
        ("structured-zstd", 30.7, "30.7 MB/s", False),
    ]
    for idx, (name, val, txt, hi) in enumerate(short_enc):
        ry = py + 204 + idx * 25.5
        if hi:
            body.append(f'  <rect x="28" y="{ry - 3.5:.1f}" width="{pw - 16:.1f}" height="21" rx="4" fill="{INDIGO_SOFT}"/>')
        body.append(
            f'  <text x="{bx - 10:.1f}" y="{ry + 10.5:.1f}" text-anchor="end" class="{"label-hi" if hi else "label"}" style="font-size:11.2px">{escape(name)}</text>'
        )
        w = max((val / 242.0) * bw, 5.0)
        fill = "url(#primaryGrad)" if hi else SLATE_BAR
        body.append(f'  <rect x="{bx:.1f}" y="{ry:.1f}" width="{w:.1f}" height="13.5" rx="3.5" fill="{fill}"/>')
        body.append(
            f'  <text x="{bx + w + 8:.1f}" y="{ry + 10.5:.1f}" class="{"val-hi" if hi else "val"}" style="font-size:10.8px">{escape(txt)}</text>'
        )

    # Pixel-aligned mini-table for 1–64 KiB short payloads
    sbox_y = py + 314
    body.extend([
        f'  <rect x="34" y="{sbox_y}" width="{pw - 28:.1f}" height="92" rx="8" fill="{BG}" stroke="{BORDER}"/>',
        f'  <text x="46" y="{sbox_y + 18}" class="sec-title">1 KiB – 64 KiB SHORT PAYLOADS (V0.3.1 · MB/s ↑ · C LIBZSTD LEADS)</text>',
        f'  <line x1="46" y1="{sbox_y + 25}" x2="{20 + pw - 26:.1f}" y2="{sbox_y + 25}" stroke="{BORDER}" stroke-width="1"/>',
    ])
    summary_rows = [
        ("1 KiB", "515.9", "610.8", "117.8", "178.5"),
        ("4 KiB", "665.0", "777.3", "121.2", "235.1"),
        ("64 KiB", "833.7", "1,144.4", "127.3", "202.4"),
    ]
    for i, (sz, yd, cd, ye, ce) in enumerate(summary_rows):
        sy_row = sbox_y + 42 + i * 18
        body.extend([
            f'  <text x="46" y="{sy_row}" class="mini-mono-hi">{escape(sz)}</text>',
            f'  <text x="104" y="{sy_row}" class="kpi-sub">Dec:</text>',
            f'  <text x="172" y="{sy_row}" text-anchor="end" class="mini-mono-hi">{escape(yd)}</text>',
            f'  <text x="180" y="{sy_row}" class="kpi-sub">vs C</text>',
            f'  <text x="256" y="{sy_row}" text-anchor="end" class="mini-mono">{escape(cd)}</text>',
            f'  <line x1="272" y1="{sy_row - 10}" x2="272" y2="{sy_row + 3}" stroke="{BORDER}" stroke-width="1"/>',
            f'  <text x="286" y="{sy_row}" class="kpi-sub">L3 Enc:</text>',
            f'  <text x="368" y="{sy_row}" text-anchor="end" class="mini-mono-hi">{escape(ye)}</text>',
            f'  <text x="376" y="{sy_row}" class="kpi-sub">vs C</text>',
            f'  <text x="444" y="{sy_row}" text-anchor="end" class="mini-mono">{escape(ce)}</text>',
        ])

    # Right panel: Single-Core Silesia L3 Decode (8 crates) & Encode (7 crates)
    rx = 20 + pw + 14
    body.extend(
        card_box(
            rx,
            py,
            pw,
            ph,
            "Single-Core Silesia L3 Decode & Encode (MB/s ↑)",
            "211.9 MB Silesia · taskset -c 4 (v0.3.0) · 8 decoders / 7 encoders",
        )
    )

    body.append(f'  <text x="{rx + 18:.1f}" y="{py + 62}" class="sec-title">DECODE L3 STREAMS (MB/s ↑)</text>')
    sc_dec = [
        ("c_libzstd", 1356.0, "1,356.0 MB/s", False),
        ("rust-zstd", 1204.2, "1,204.2 MB/s", False),
        ("yolowzstd", 1110.7, "1,110.7 MB/s (81.9% C)", True),
        ("zstd-pure-rs", 1038.7, "1,038.7 MB/s", False),
        ("structured-zstd", 1003.8, "1,003.8 MB/s", False),
        ("zstd-rs", 684.2, "684.2 MB/s", False),
        ("oxiarc-zstd", 368.2, "368.2 MB/s", False),
        ("ruzstd", 305.1, "305.1 MB/s", False),
    ]
    bx2 = rx + 122.0
    bw2 = 176.0
    for idx, (name, val, txt, hi) in enumerate(sc_dec):
        ry = py + 70 + idx * 19.5
        if hi:
            body.append(f'  <rect x="{rx + 10:.1f}" y="{ry - 3:.1f}" width="{pw - 20:.1f}" height="17.5" rx="4" fill="{TEAL_SOFT}"/>')
        body.append(
            f'  <text x="{bx2 - 10:.1f}" y="{ry + 9:.1f}" text-anchor="end" class="{"label-hi" if hi else "label"}" style="font-size:10.8px">{escape(name)}</text>'
        )
        w = max((val / 1356.0) * bw2, 6.0)
        fill = "url(#tealGrad)" if hi else SLATE_BAR
        body.append(f'  <rect x="{bx2:.1f}" y="{ry:.1f}" width="{w:.1f}" height="10.5" rx="3" fill="{fill}"/>')
        body.append(
            f'  <text x="{bx2 + w + 8:.1f}" y="{ry + 9:.1f}" class="{"val-teal" if hi else "val"}" style="font-size:10.5px">{escape(txt)}</text>'
        )

    body.append(f'  <line x1="{rx + 14:.1f}" y1="{py + 231}" x2="{rx + pw - 14:.1f}" y2="{py + 231}" stroke="{BORDER}" stroke-width="1"/>')
    body.append(f'  <text x="{rx + 18:.1f}" y="{py + 247}" class="sec-title">ENCODE L3 STREAMS (MB/s ↑ · COMPRESSION RATIO)</text>')
    sc_enc = [
        ("c_libzstd", 255.2, "255.2 MB/s (3.20x)", False),
        ("rust-zstd", 238.2, "238.2 MB/s (3.20x)", False),
        ("structured-zstd", 236.2, "236.2 MB/s (3.19x)", False),
        ("yolowzstd", 218.4, "218.4 MB/s (3.15x)", True),
        ("zstd-pure-rs", 195.0, "195.0 MB/s (3.20x)", False),
        ("zstd-rs", 91.3, "91.3 MB/s (3.18x)", False),
        ("oxiarc-zstd", 46.1, "46.1 MB/s (2.88x)", False),
    ]
    for idx, (name, val, txt, hi) in enumerate(sc_enc):
        ry = py + 255 + idx * 19.5
        if hi:
            body.append(f'  <rect x="{rx + 10:.1f}" y="{ry - 3:.1f}" width="{pw - 20:.1f}" height="17.5" rx="4" fill="{INDIGO_SOFT}"/>')
        body.append(
            f'  <text x="{bx2 - 10:.1f}" y="{ry + 9:.1f}" text-anchor="end" class="{"label-hi" if hi else "label"}" style="font-size:10.8px">{escape(name)}</text>'
        )
        w = max((val / 255.2) * bw2, 6.0)
        fill = "url(#primaryGrad)" if hi else SLATE_BAR
        body.append(f'  <rect x="{bx2:.1f}" y="{ry:.1f}" width="{w:.1f}" height="10.5" rx="3" fill="{fill}"/>')
        body.append(
            f'  <text x="{bx2 + w + 8:.1f}" y="{ry + 9:.1f}" class="{"val-hi" if hi else "val"}" style="font-size:10.5px">{escape(txt)}</text>'
        )

    body.append(
        f'  <text x="{rx + 18:.1f}" y="{py + ph - 14}" class="kpi-sub">'
        + escape("ruzstd is decoder-only (—). Decode L19: yolowzstd 1,068.3 vs C 1,216.9 MB/s (87.8%).")
        + "</text>"
    )

    body.append(
        '  <text x="24" y="521" class="kpi-sub">'
        + escape(
            "Short payloads: v0.3.1 (dickens prefixes, median of 5 batch loops). "
            "Silesia L3/L19: v0.3.0 (211.9 MB, taskset -c 4, median of 5 dec / 2 enc rounds)."
        )
        + "</text>"
    )

    (OUT / "singlecore-short-bench.svg").write_text(svg_doc(width, height, body), encoding="utf-8")


def make_architecture() -> None:
    width, height = 1040, 370
    body = header_band(
        width,
        "yolowzstd 0.3.1 Architecture — Pure-Rust RFC 8878 Zstandard Engine",
        "Zero runtime dependencies (std only) · 6-tier LZ77/Optimal encoder, 13-GPR BMI2/AVX2 decoder & persistent pool",
        "Rust 2024 · MIT",
    )

    stages = [
        (
            "1. Frame & Safety",
            "RFC 8878 & DoS Bounds",
            [
                ("Multi-frame & skippable", None),
                ("64 B 2× XXH64 checksum", None),
                ("Bounded 1t reserve & FCS", None),
                ("MT block-bound FCS scan", None),
                ("deny(unsafe_op_in_unsafe_fn)", "9.8px"),
            ],
            INDIGO,
            INDIGO_SOFT,
            INDIGO_BORDER,
        ),
        (
            "2. Entropy Engine",
            "huff_bmi2.rs & entropy.rs",
            [
                ("13-GPR BMI2 4-way Huff asm", None),
                ("4-lookup/load FSE decode", None),
                ("Branchless dual-table read", None),
                ("MDL / min-KL KKT FSE norm", None),
                ("O(n) Kraft Huff & BMI2 emit", None),
            ],
            BLUE,
            BLUE_SOFT,
            BLUE_BORDER,
        ),
        (
            "3. Sequence & LZ77",
            "dec/seq.rs · lz/ · row.rs",
            [
                ("SWAR + BMI2 batch seq dec", None),
                ("32 B AVX2 + vpshufb copy", None),
                ("6 tiers L1–22 (Fast/Row/BT4)", None),
                ("Generational hash epochs", None),
                ("> 4 GiB Chain<usize> fallback", None),
            ],
            TEAL,
            TEAL_SOFT,
            TEAL_BORDER,
        ),
        (
            "4. Optimal Parser",
            "opt/bt.rs · stats.rs · mod.rs",
            [
                ("L16–22 exact BT4 suffix tree", None),
                ("PREFETCHT0 child prefetch", None),
                ("L1d dp_cost SoA (18.0 KiB)", None),
                ("3-state repcode & Pareto DP", None),
                ("Q3 entropy lit/seq cost model", None),
            ],
            EMERALD,
            EMERALD_SOFT,
            EMERALD_BORDER,
        ),
        (
            "5. Multi-Core Pool",
            "pool.rs & mt.rs (Zero-Dep)",
            [
                ("Zero-dep 64 B-aligned pool", None),
                ("Ski-rental spin-then-park", None),
                ("std::thread::scope fallback", None),
                ("Valid concat Zstd frames", None),
                ("Zero-zeroing parallel dec", None),
            ],
            AMBER,
            AMBER_SOFT,
            AMBER_BORDER,
        ),
    ]

    gap = 14.0
    sw = (width - 40 - 4 * gap) / 5
    sy, sh = 86, 194
    for i, (title, sub, bullets, col, bg, bd) in enumerate(stages):
        sx = 20 + i * (sw + gap)
        body.extend([
            f'  <rect x="{sx:.1f}" y="{sy}" width="{sw:.1f}" height="{sh}" rx="10" fill="{CARD}" stroke="{bd}" stroke-width="1.5" filter="url(#cardShadow)"/>',
            f'  <rect x="{sx:.1f}" y="{sy}" width="{sw:.1f}" height="48" rx="10" fill="{bg}"/>',
            f'  <rect x="{sx:.1f}" y="{sy + 38}" width="{sw:.1f}" height="10" fill="{bg}"/>',
            f'  <text x="{sx + 12:.1f}" y="{sy + 21}" class="label-hi" fill="{col}">{escape(title)}</text>',
            f'  <text x="{sx + 12:.1f}" y="{sy + 38}" class="kpi-sub">{escape(sub)}</text>',
        ])
        for j, (b, fsize) in enumerate(bullets):
            by = sy + 68 + j * 24
            style_attr = f' style="font-size:{fsize}"' if fsize else ""
            body.append(f'  <circle cx="{sx + 12:.1f}" cy="{by - 3.5:.1f}" r="2.4" fill="{col}"/>')
            body.append(f'  <text x="{sx + 19:.1f}" y="{by:.1f}" class="note"{style_attr}>{escape(b)}</text>')
        if i < 4:
            ax1 = sx + sw + 2
            ax2 = sx + sw + gap - 2
            ay = sy + sh / 2
            body.append(
                f'  <line x1="{ax1:.1f}" y1="{ay:.1f}" x2="{ax2:.1f}" y2="{ay:.1f}" '
                f'stroke="{INDIGO}" stroke-width="1.8" marker-end="url(#arrow)"/>'
            )

    by = 296
    body.extend([
        f'  <rect x="20" y="{by}" width="{width - 40}" height="56" rx="10" fill="{CARD}" stroke="{BORDER}" filter="url(#cardShadow)"/>',
        f'  <text x="38" y="{by + 23}" class="label-hi">Unified API:</text>',
        f'  <text x="122" y="{by + 23}" class="code">compress · decompress · Compressor · Decompressor · with_threads(0)</text>',
        f'  <text x="38" y="{by + 43}" class="panel-sub">'
        + escape(
            "Runtime AVX2/BMI1/BMI2 dispatch · SSE2 & AArch64 NEON baselines · Scalar fallback · Linux PROT_NONE tests · #![deny(unsafe_op_in_unsafe_fn)]"
        )
        + "</text>",
    ])

    (OUT / "architecture.svg").write_text(svg_doc(width, height, body), encoding="utf-8")


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    make_hero_zstd_bench()
    make_multicore_bench()
    make_singlecore_short_bench()
    make_architecture()
    print("Generated 4 SVG figures in", OUT)


if __name__ == "__main__":
    main()
