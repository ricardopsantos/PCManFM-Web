# summary: contract tests for the loading indicators (R164-R166) — the page-side pieces that ui_smoke exercises in a browser. Restored for 2.0: it reads only index.html.
import re
from pathlib import Path


PAGE = (Path(__file__).resolve().parent.parent / "index.html").read_text()


def test_r164_a_bar_under_the_toolbar_waits_300ms_and_respects_reduced_motion():
    assert 'id="busybar"' in PAGE and "setTimeout(() => { BUSY.timer = 0;" in PAGE and "}, 300);" in PAGE
    assert "prefers-reduced-motion:reduce" in PAGE and "#busybar i{animation:none" in PAGE
    assert "document.body.setAttribute('aria-busy', 'true')" in PAGE


def test_r164_every_api_call_counts_except_quiet_ones_and_the_disk_poll_is_quiet():
    assert "if (!opts.quiet) { BUSY.requests++" in PAGE and "BUSY.requests--" in PAGE
    assert re.search(r"/api/disk', \{params: \{path: p\}, quiet: true\}", PAGE)


def test_r165_tasks_have_a_label_and_stop_only_where_stopping_is_safe():
    assert 'id="st-busy"' in PAGE and "function task(label, stop = true)" in PAGE
    for label in ("Looking for recently modified files", "Looking for recently created files", "Looking for junk files", "Reading the capture dates", "Computing the checksum"):
        assert label in PAGE, label
    for label in ("Extracting ", "Compressing", "Encrypting", "Decrypting", "Renaming", "Emptying the trash can"):
        assert re.search(r"task\('" + label + r"[^']*'(?: \+ [^)]*)?, false\)", PAGE), label        # not stoppable
    assert "if (e && e.stopped) return toast('Stopped')" in PAGE


def test_r166_dialogs_that_wait_show_a_spinner_and_stop_and_switch_their_buttons_off():
    assert "async function inDialog(" in PAGE and "b.el.disabled = true" in PAGE
    for needle in ("'Searching file names…'", "'Searching inside files…'", "Reading the dates photos were taken", "waitRow('Calculating", "waitRow('Reading the archive"):
        assert needle in PAGE, needle
    assert "[spinner(), ' calculating…']" in PAGE and "info.replaceChildren(spinner(), ' Searching…')" in PAGE


def test_r167_viewers_and_info_windows_close_when_tapped_outside_but_forms_do_not():
    assert "if (opts.outside) {" in PAGE and "pressedOutside" in PAGE
    assert "{outside: true, ...opts}" in PAGE                                  # every viewer
    for needle in ("await dialog('File Properties', dl, undefined, {outside: true})", "{head, outside: true}", "'Keyboard Shortcuts'"):
        assert needle in PAGE, needle
    for form in ("dialog('Find Files'", "dialog('Find by Date'", "dialog('Preferences'"):
        line = next(l for l in PAGE.splitlines() if form in l)
        assert "outside" not in line, form

