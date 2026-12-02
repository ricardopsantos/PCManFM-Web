# summary: R500 - every control in the page's static markup has a name a screen reader can say, messages are announced and dialogs are labelled.
import re
from html.parser import HTMLParser
from pathlib import Path

PAGE = (Path(__file__).resolve().parent.parent / "index.html").read_text()
MARKUP = re.sub(r"<script.*?</script>|<style.*?</style>", "", PAGE, flags=re.S)


class Controls(HTMLParser):
    def __init__(self):
        super().__init__()
        self.unnamed, self.button, self.in_label, self.seen = [], None, 0, 0

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        named = a.get("aria-label") or a.get("aria-labelledby")
        if tag == "label":
            self.in_label += 1
        elif tag == "button":
            self.button = [a, ""]
        elif tag in ("input", "select", "textarea", "progress") and "hidden" not in a and a.get("type") != "hidden":
            self.seen += 1
            if not (named or self.in_label):
                self.unnamed.append((tag, a.get("id")))

    def handle_data(self, data):
        if self.button:
            self.button[1] += data

    def handle_endtag(self, tag):
        if tag == "label":
            self.in_label -= 1
        elif tag == "button" and self.button:
            a, text = self.button
            self.seen += 1
            if not (a.get("aria-label") or any(c.isalnum() for c in text)):
                self.unnamed.append(("button", a.get("id")))
            self.button = None


def test_r500_every_control_has_a_name():
    p = Controls()
    p.feed(MARKUP)
    assert p.seen >= 19 and p.unnamed == []


def test_r500_messages_are_announced_and_dialogs_labelled():
    assert re.search(r'<div id="toast" role="status" aria-live="polite">', MARKUP)
    assert "t.setAttribute('role', err ? 'alert' : 'status')" in PAGE
    assert "d.setAttribute('aria-labelledby', head.id)" in PAGE
