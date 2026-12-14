#!/usr/bin/env python3
"""Ubah rekaman ANSI TUI menjadi HTML yang bisa di-screenshot."""

import html
import sys

import pyte

COLS, ROWS = 100, 30

# Warna terminal -> CSS
FG = {
    "default": "#e6e6e6",
    "black": "#1c1c1c",
    "red": "#e06c75",
    "green": "#98c379",
    "brown": "#d19a66",
    "yellow": "#e5c07b",
    "blue": "#61afef",
    "magenta": "#c678dd",
    "cyan": "#56b6c2",
    "white": "#ffffff",
}


def color_name(value):
    if isinstance(value, str):
        return value
    # pyte memakai nama untuk 0..7, angka hex-string untuk sisanya
    names = ["black", "red", "green", "brown", "blue", "magenta", "cyan", "white"]
    try:
        return names[int(value) % 8]
    except (ValueError, TypeError):
        return "default"


def main(path_in, path_out):
    data = open(path_in, "rb").read()
    # Buang jejak dari `script`/shell setelah TUI dibunuh agar tidak menimpa frame.
    # Potong tepat sebelum TUI keluar dari alternate screen: state pada titik
    # itu adalah frame penuh yang sudah selesai digambar.
    cut = len(data)
    for marker in (b"\x1b[?1049l", b"Session terminated", b"killing shell"):
        idx = data.find(marker)
        if idx != -1:
            cut = min(cut, idx)
    data = data[:cut]
    raw = data.decode("utf-8", errors="ignore")

    screen = pyte.Screen(COLS, ROWS)
    stream = pyte.Stream(screen)
    stream.feed(raw)

    rows_html = []
    for y in range(ROWS):
        spans = []
        current_color = None
        buf = []
        for x in range(COLS):
            char = screen.buffer[y][x]
            fg = color_name(char.fg)
            bold = char.bold
            if fg != current_color:
                if buf:
                    spans.append((current_color, bold, "".join(buf)))
                buf = []
                current_color = fg
            buf.append(char.data or " ")
        if buf:
            spans.append((current_color, bold, "".join(buf)))

        line = "".join(
            f'<span style="color:{FG.get(c, FG["default"])}'
            f'{";font-weight:700" if b else ""}">{html.escape(text)}</span>'
            for c, b, text in spans
        )
        rows_html.append(f"<div>{line or '&nbsp;'}</div>")

    page = f"""<!doctype html>
<html><head><meta charset="utf-8"><title>Legus TUI</title>
<style>
  html,body {{ margin:0; padding:0;
    background:#0e1016 radial-gradient(circle at 50% 30%, #1b2130 0%, #0b0d12 70%); }}
  body {{ min-height:100vh; display:flex; align-items:center;
          justify-content:center; padding:16px; box-sizing:border-box; }}
  .win {{ background:#0b0b0b; border:1px solid #242424; border-radius:8px;
          overflow:hidden; box-shadow:0 12px 40px rgba(0,0,0,.6); }}
  .bar {{ display:flex; gap:8px; align-items:center; padding:8px 10px;
         background:#161616; font:600 12px system-ui,sans-serif; color:#8a8a8a; }}
  .dot {{ width:10px; height:10px; border-radius:50%; }}
  /* {COLS} kolom harus muat tanpa terpotong: lebar glyph monospace ~0.6em. */
  pre {{ margin:0; padding:10px 12px; color:#e6e6e6; overflow:hidden;
         font-family:"Droid Sans Mono","DejaVu Sans Mono",monospace;
         font-size:clamp(7px, calc((100vw - 56px) / {COLS * 0.6:.0f}), 13px);
         line-height:1.35; white-space:pre; letter-spacing:0; }}
</style></head>
<body>
  <div class="win">
    <div class="bar">
      <span class="dot" style="background:#e06c75"></span>
      <span class="dot" style="background:#e5c07b"></span>
      <span class="dot" style="background:#98c379"></span>
      <span>legus tui -p groq</span>
    </div>
    <pre>{"".join(rows_html)}</pre>
  </div>
</body></html>"""
    open(path_out, "w", encoding="utf-8").write(page)
    print(f"ditulis {path_out}")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
