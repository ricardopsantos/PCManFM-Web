# summary: R200 - the page's stylesheet follows the Web App Design Language (flavour 1 Desktop, shell): tokens, fonts, type scale, spacing, radii, contrast. Restored for 2.0: it reads only index.html.
import re
from pathlib import Path


PAGE = (Path(__file__).resolve().parent.parent / "index.html").read_text()
CSS = PAGE[PAGE.index("<style"):PAGE.index("</style>")]
TOKENS_END = CSS.index("*{box-sizing")
BODY_CSS = CSS[TOKENS_END:]


def _lum(h):
    h = "#" + "".join(ch * 2 for ch in h[1:]) if len(h) == 4 else h
    c = [int(h[i:i + 2], 16) / 255 for i in (1, 3, 5)]
    c = [v / 12.92 if v <= .03928 else ((v + .055) / 1.055) ** 2.4 for v in c]
    return .2126 * c[0] + .7152 * c[1] + .0722 * c[2]


def _ratio(a, b):
    la, lb = sorted((_lum(a), _lum(b)), reverse=True)
    return (la + .05) / (lb + .05)


def _block(dark):
    m = re.search(r":root:not\(\[data-theme=\"light\"\]\) \{\s*([^}]*)\}" if dark else r":root\{([^}]*)\}", CSS)
    return dict(re.findall(r"(--[\w-]+):([^;]+)", m.group(1)))


def test_house_font_stacks_tokens_and_color_scheme():
    assert '--font-sans:system-ui,-apple-system,"Segoe UI",Roboto,"Noto Sans","DejaVu Sans",sans-serif' in CSS
    assert '--font-mono:ui-monospace,"SF Mono",Menlo,Consolas,"DejaVu Sans Mono",monospace' in CSS
    assert "color-scheme:light dark" in CSS and "Piboto" not in PAGE
    light, dark = _block(False), _block(True)
    assert light["--accent"] == "#2c68a6" and light["--dim"] == "#5d6675" and dark["--accent"] == "#6aa6e0" and dark["--accent-fg"] == "#10151b"
    for name in ("--sp-half", "--sp", "--sp-2x", "--sp-4x"):
        assert name in light
    assert (light["--sp-half"], light["--sp"], light["--sp-2x"], light["--sp-4x"]) == ("8px", "16px", "32px", "64px")


def test_the_old_token_names_are_gone():
    for old in ("--selfg", "--danger", "--tk:", "--ts:", "--tc:", "--tm:", "--tf:", "--tb:", "--tt:", "var(--tk)", "var(--tt)"):
        assert old not in PAGE, old


def test_palette_contrast_holds_in_light_and_dark():
    for dark in (False, True):
        t = _block(False) | (_block(True) if dark else {})
        for fg in ("--fg", "--dim", "--accent", "--ok", "--warn", "--bad"):
            for bg in ("--bg", "--panel", "--view"):
                assert _ratio(t[fg], t[bg]) >= 4.5, (dark, fg, bg)
        assert _ratio(t["--accent-fg"], t["--accent"]) >= 4.5, ("primary button", dark)
        assert _ratio(t["--sel-fg"], t["--sel"]) >= 4.5, ("selection", dark)
        for n in range(1, 7):
            for bg in ("--bg", "--panel", "--view"):
                assert _ratio(t[f"--cat-{n}"], t[bg]) >= 4.5, (dark, n, bg)


def test_no_literal_colours_outside_the_tokens_except_the_media_backdrop():
    # the image/video viewer is black in both themes (a photo backdrop), a framed document is paper-white
    assert set(re.findall(r"#[0-9a-fA-F]{3,8}\b", BODY_CSS)) <= {"#111", "#ddd", "#ccc", "#9cc4ee", "#fff"}
    assert not re.search(r"(?:background|color):#(?:222|fff)\b", BODY_CSS.replace("background:#fff;display:block", ""))


def test_radii_and_font_sizes_are_tokens():
    assert not re.search(r"border-radius:\d+px", BODY_CSS)
    sizes = re.findall(r"font-size:([^;}]*)", BODY_CSS)
    allowed = {"var(--fs-body)", "var(--fs-secondary)", "var(--fs-caption)", "var(--fs-title)", "var(--fs-value)", "var(--fs-mono)", "inherit",
               "20px", "18px", "16px", "var(--ico)", "calc(var(--ico)*.4)", "calc(var(--ico)*.42)"}   # icon sizes (16/18/20) and the iOS 16 px input floor
    assert set(sizes) <= allowed, set(sizes) - allowed
    assert "font:var(--fs-mono)" in CSS and not re.search(r"font:\d+(?:\.\d+)?px", BODY_CSS)


def test_gaps_and_margins_are_spacing_tokens_and_paddings_are_on_the_scale():
    for prop, val in re.findall(r"((?:margin|gap|column-gap|row-gap)[a-z-]*):([^;}]*)", BODY_CSS):
        if val.strip() in ("0", "auto") or "auto" in val or prop == "margin-left":
            continue
        for px in re.findall(r"(?<![\w.-])(\d+)px", val):
            assert px == "0", f"{prop}:{val}"
    for val in re.findall(r"(?<![-\w])padding[a-z-]*:([^;}]*)", BODY_CSS):
        for px in re.findall(r"(?<![\w.-])(\d+)px", val):
            assert int(px) in (0, 4, 8, 12, 16, 32), f"padding:{val}"


def test_virtualizer_reads_the_view_spacing_from_the_tokens():
    assert "--vpad:var(--sp-half)" in CSS and "--vgap:var(--sp-half)" in CSS and "--vcol:var(--sp)" in CSS
    assert "cssPx('--vpad')" in PAGE and "cssPx('--vgap')" in PAGE and "cssPx('--vcol')" in PAGE
    for stale in ("vw.clientWidth - 12 + 2", "v.pad = 6", "v.pad = 4", "COMPACT_COL + 12", "t = 4 + k"):
        assert stale not in PAGE, stale


def test_phone_type_scale_follows_the_paper_column():
    assert "@media (max-width:768px){:root{--fs-body:14px;--fs-secondary:13px;--fs-caption:12px;--fs-mono:13px}}" in CSS


def test_r201_destructive_buttons_and_menu_items_are_red_and_image_viewer_shows_loading():
    # Danger buttons are filled --bad (design language v1.17); menu items are --bad text.
    assert re.search(r"\.btn\.dang,\.btn\.dang:hover\{background:var\(--bad\)[^}]*color:var\(--accent-fg\)", CSS)
    assert ".mi.bad:not(.dis):not(:hover):not(:focus){color:var(--bad)}" in CSS
    assert "(it.danger ? ' bad' : '')" in PAGE
    assert "{label: 'Delete', danger: true, title: 'Move to the trash can'" in PAGE
    assert PAGE.count("'Move to Trash', true, true)") >= 5          # every trash confirm is a danger button Enter still confirms
    assert "{label: 'Delete Permanently', danger: true" in PAGE and "{label: 'Empty Trash Can', danger: true" in PAGE
    # Deleting the viewed file shows the busy chip, and an image step shows a spinner until the picture is in.
    assert "task('Moving to the trash can…', false);\n  try {\n    for (const path of withLive([it]))" in PAGE
    assert "wait.hidden = img.complete" in PAGE and "[img, wait, cap]" in PAGE


def test_r448_v121_guarded_dark_blocks_cat_tokens_and_z_scale():
    for name in ("index.html",):
        page = (Path(__file__).resolve().parent.parent / name).read_text()
        assert ':root:not([data-theme="light"])' in page and ':root[data-theme="dark"]' in page and page.count("--cat-6:") == 3, name
        assert set(re.findall(r"z-index:\s*(\d+)", page)) <= {"1", "10", "20", "30", "40"}, name


def test_r449_toolbar_icon_buttons_are_28px_squares():
    assert ".tb{background:none;border:1px solid transparent;border-radius:var(--r-sm);padding:0;width:28px;height:28px;" in PAGE
