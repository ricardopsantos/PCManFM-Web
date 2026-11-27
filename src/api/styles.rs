//! Styles and policies shared with the Python edition, copied verbatim from server.py.

pub const HOUSE_TOKENS: &str = r#"
:root{color-scheme:light dark;--font-sans:system-ui,-apple-system,"Segoe UI",Roboto,"Noto Sans","DejaVu Sans",sans-serif;--font-mono:ui-monospace,"SF Mono",Menlo,Consolas,"DejaVu Sans Mono",monospace;--bg:#edeef0;--view:#fff;--fg:#1f2328;--dim:#5d6675;--line:#c9ccd1;--accent:#2c68a6;--accent-fg:#fff;--bad:#b3261e;--fs-body:13px;--fs-title:16px;--fs-mono:12px;--r-sm:3px;--r-md:4px;--r-lg:6px;--sp-half:8px;--sp:16px;--sp-2x:32px}
@media (prefers-color-scheme:dark){:root{--bg:#2b2d31;--view:#1f2124;--fg:#e4e6ea;--dim:#a6aebb;--line:#45484e;--accent:#6aa6e0;--accent-fg:#10151b;--bad:#ef8b84}}
@media (max-width:768px){:root{--fs-body:14px;--fs-mono:13px}}
"#;

pub const PREVIEW_STYLE: &str = r#"
:root{color-scheme:light dark;--font-sans:system-ui,-apple-system,"Segoe UI",Roboto,"Noto Sans","DejaVu Sans",sans-serif;--font-mono:ui-monospace,"SF Mono",Menlo,Consolas,"DejaVu Sans Mono",monospace;--bg:#edeef0;--view:#fff;--fg:#1f2328;--dim:#5d6675;--line:#c9ccd1;--accent:#2c68a6;--accent-fg:#fff;--bad:#b3261e;--fs-body:13px;--fs-title:16px;--fs-mono:12px;--r-sm:3px;--r-md:4px;--r-lg:6px;--sp-half:8px;--sp:16px;--sp-2x:32px}
@media (prefers-color-scheme:dark){:root{--bg:#2b2d31;--view:#1f2124;--fg:#e4e6ea;--dim:#a6aebb;--line:#45484e;--accent:#6aa6e0;--accent-fg:#10151b;--bad:#ef8b84}}
@media (max-width:768px){:root{--fs-body:14px;--fs-mono:13px}}

body{font:var(--fs-title)/1.55 var(--font-sans);color:var(--fg);background:var(--view);max-width:860px;margin:0 auto;padding:var(--sp) var(--sp) var(--sp-2x);overflow-wrap:anywhere}
img,video{max-width:100%;height:auto}
pre{background:rgba(127,127,127,.14);padding:var(--sp-half) var(--sp);border-radius:var(--r-lg);overflow:auto}
code{font:var(--fs-mono)/1.45 var(--font-mono);background:rgba(127,127,127,.14);padding:1px 4px;border-radius:var(--r-sm)}
pre code{background:none;padding:0}
table{border-collapse:collapse;display:block;overflow:auto}
th,td{border:1px solid var(--line);padding:4px var(--sp-half)}
blockquote{margin:0;padding-left:var(--sp);border-left:3px solid var(--line);color:var(--dim)}
a{color:var(--accent)}
"#;

pub const PREVIEW_CSP: &str = "default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'unsafe-inline'; form-action 'none'; sandbox allow-popups allow-popups-to-escape-sandbox";

pub const FILE_VIEW_STYLE_TAIL: &str = r#"
html,body{height:100%;margin:0}
body{font:var(--fs-body)/1.4 var(--font-sans);color:var(--fg);background:var(--view);display:flex;flex-direction:column}
header{display:flex;gap:var(--sp-half);align-items:center;padding:var(--sp-half) var(--sp);background:var(--bg);border-bottom:1px solid var(--line);flex:none;flex-wrap:wrap}
header b{overflow:hidden;text-overflow:ellipsis;white-space:nowrap;min-width:0;flex:1 1 140px}
header small{color:var(--dim);white-space:nowrap}
header a{color:inherit;text-decoration:none;border:1px solid var(--line);border-radius:var(--r-md);padding:4px 12px;background:var(--view);white-space:nowrap}
header a:hover,header button:hover{border-color:var(--accent)}
header form{margin:0;display:flex}
header button{font:inherit;color:var(--accent-fg);border:1px solid var(--bad);border-radius:var(--r-md);padding:4px 12px;background:var(--bad);white-space:nowrap}
header a.off{opacity:.4;pointer-events:none}
header button.plain{color:inherit;border-color:var(--line);background:var(--view)}
main{flex:1;min-height:0;overflow:auto;display:flex}
main.media{align-items:center;justify-content:center;background:#111}
main img,main video{max-width:100%;max-height:100%;object-fit:contain}
main.full{align-items:flex-start;justify-content:flex-start}
main.full img{max-width:none;max-height:none;object-fit:none;flex:none}
main iframe,main object{flex:1;border:0;width:100%;height:100%;background:var(--view)}
main audio{width:min(92vw,520px)}
main p.note{padding:var(--sp)}
table.code{border-collapse:collapse;font:var(--fs-mono)/1.45 var(--font-mono);width:100%;align-self:flex-start}
table.code td{padding:0 var(--sp-half);vertical-align:top;white-space:pre-wrap;overflow-wrap:anywhere}
table.code td.ln{text-align:right;color:var(--dim);user-select:none;-webkit-user-select:none;white-space:nowrap;border-right:1px solid var(--line);width:1%}
"#;

pub const FILE_VIEW_CSP: &str = "default-src 'none'; img-src 'self' data:; media-src 'self'; frame-src 'self'; object-src 'self'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'self'; frame-ancestors 'self'";

pub const IMG_FALLBACK_JS: &str = r#"var i=document.querySelector('main img');function f(){if(!i.dataset.r){i.dataset.r=1;i.src=i.dataset.raw}}i.addEventListener('error',f);if(i.complete&&!i.naturalWidth)f()"#;

/// Pygments' HtmlFormatter style sheets ("default", and "monokai" in dark mode) for the code table, as Python makes them.
pub const CODE_CSS: &str = r#"pre { line-height: 125%; }
td.linenos .normal { color: inherit; background-color: transparent; padding-left: 5px; padding-right: 5px; }
span.linenos { color: inherit; background-color: transparent; padding-left: 5px; padding-right: 5px; }
td.linenos .special { color: #000000; background-color: #ffffc0; padding-left: 5px; padding-right: 5px; }
span.linenos.special { color: #000000; background-color: #ffffc0; padding-left: 5px; padding-right: 5px; }
table.code .hll { background-color: #ffffcc }
table.code { background: #f8f8f8; }
table.code .c { color: #3D7B7B; font-style: italic } /* Comment */
table.code .err { border: 1px solid #F00 } /* Error */
table.code .k { color: #008000; font-weight: bold } /* Keyword */
table.code .o { color: #666 } /* Operator */
table.code .ch { color: #3D7B7B; font-style: italic } /* Comment.Hashbang */
table.code .cm { color: #3D7B7B; font-style: italic } /* Comment.Multiline */
table.code .cp { color: #9C6500 } /* Comment.Preproc */
table.code .cpf { color: #3D7B7B; font-style: italic } /* Comment.PreprocFile */
table.code .c1 { color: #3D7B7B; font-style: italic } /* Comment.Single */
table.code .cs { color: #3D7B7B; font-style: italic } /* Comment.Special */
table.code .gd { color: #A00000 } /* Generic.Deleted */
table.code .ge { font-style: italic } /* Generic.Emph */
table.code .ges { font-weight: bold; font-style: italic } /* Generic.EmphStrong */
table.code .gr { color: #E40000 } /* Generic.Error */
table.code .gh { color: #000080; font-weight: bold } /* Generic.Heading */
table.code .gi { color: #008400 } /* Generic.Inserted */
table.code .go { color: #717171 } /* Generic.Output */
table.code .gp { color: #000080; font-weight: bold } /* Generic.Prompt */
table.code .gs { font-weight: bold } /* Generic.Strong */
table.code .gu { color: #800080; font-weight: bold } /* Generic.Subheading */
table.code .gt { color: #04D } /* Generic.Traceback */
table.code .kc { color: #008000; font-weight: bold } /* Keyword.Constant */
table.code .kd { color: #008000; font-weight: bold } /* Keyword.Declaration */
table.code .kn { color: #008000; font-weight: bold } /* Keyword.Namespace */
table.code .kp { color: #008000 } /* Keyword.Pseudo */
table.code .kr { color: #008000; font-weight: bold } /* Keyword.Reserved */
table.code .kt { color: #B00040 } /* Keyword.Type */
table.code .m { color: #666 } /* Literal.Number */
table.code .s { color: #BA2121 } /* Literal.String */
table.code .na { color: #687822 } /* Name.Attribute */
table.code .nb { color: #008000 } /* Name.Builtin */
table.code .nc { color: #00F; font-weight: bold } /* Name.Class */
table.code .no { color: #800 } /* Name.Constant */
table.code .nd { color: #A2F } /* Name.Decorator */
table.code .ni { color: #717171; font-weight: bold } /* Name.Entity */
table.code .ne { color: #CB3F38; font-weight: bold } /* Name.Exception */
table.code .nf { color: #00F } /* Name.Function */
table.code .nl { color: #767600 } /* Name.Label */
table.code .nn { color: #00F; font-weight: bold } /* Name.Namespace */
table.code .nt { color: #008000; font-weight: bold } /* Name.Tag */
table.code .nv { color: #19177C } /* Name.Variable */
table.code .ow { color: #A2F; font-weight: bold } /* Operator.Word */
table.code .w { color: #BBB } /* Text.Whitespace */
table.code .mb { color: #666 } /* Literal.Number.Bin */
table.code .mf { color: #666 } /* Literal.Number.Float */
table.code .mh { color: #666 } /* Literal.Number.Hex */
table.code .mi { color: #666 } /* Literal.Number.Integer */
table.code .mo { color: #666 } /* Literal.Number.Oct */
table.code .sa { color: #BA2121 } /* Literal.String.Affix */
table.code .sb { color: #BA2121 } /* Literal.String.Backtick */
table.code .sc { color: #BA2121 } /* Literal.String.Char */
table.code .dl { color: #BA2121 } /* Literal.String.Delimiter */
table.code .sd { color: #BA2121; font-style: italic } /* Literal.String.Doc */
table.code .s2 { color: #BA2121 } /* Literal.String.Double */
table.code .se { color: #AA5D1F; font-weight: bold } /* Literal.String.Escape */
table.code .sh { color: #BA2121 } /* Literal.String.Heredoc */
table.code .si { color: #A45A77; font-weight: bold } /* Literal.String.Interpol */
table.code .sx { color: #008000 } /* Literal.String.Other */
table.code .sr { color: #A45A77 } /* Literal.String.Regex */
table.code .s1 { color: #BA2121 } /* Literal.String.Single */
table.code .ss { color: #19177C } /* Literal.String.Symbol */
table.code .bp { color: #008000 } /* Name.Builtin.Pseudo */
table.code .fm { color: #00F } /* Name.Function.Magic */
table.code .vc { color: #19177C } /* Name.Variable.Class */
table.code .vg { color: #19177C } /* Name.Variable.Global */
table.code .vi { color: #19177C } /* Name.Variable.Instance */
table.code .vm { color: #19177C } /* Name.Variable.Magic */
table.code .il { color: #666 } /* Literal.Number.Integer.Long */
@media (prefers-color-scheme:dark){pre { line-height: 125%; }
td.linenos .normal { color: inherit; background-color: transparent; padding-left: 5px; padding-right: 5px; }
span.linenos { color: inherit; background-color: transparent; padding-left: 5px; padding-right: 5px; }
td.linenos .special { color: #000000; background-color: #ffffc0; padding-left: 5px; padding-right: 5px; }
span.linenos.special { color: #000000; background-color: #ffffc0; padding-left: 5px; padding-right: 5px; }
table.code .hll { background-color: #49483e }
table.code { background: #272822; color: #F8F8F2 }
table.code .c { color: #959077 } /* Comment */
table.code .err { color: #ED007E; background-color: #1E0010 } /* Error */
table.code .esc { color: #F8F8F2 } /* Escape */
table.code .g { color: #F8F8F2 } /* Generic */
table.code .k { color: #66D9EF } /* Keyword */
table.code .l { color: #AE81FF } /* Literal */
table.code .n { color: #F8F8F2 } /* Name */
table.code .o { color: #FF4689 } /* Operator */
table.code .x { color: #F8F8F2 } /* Other */
table.code .p { color: #F8F8F2 } /* Punctuation */
table.code .ch { color: #959077 } /* Comment.Hashbang */
table.code .cm { color: #959077 } /* Comment.Multiline */
table.code .cp { color: #959077 } /* Comment.Preproc */
table.code .cpf { color: #959077 } /* Comment.PreprocFile */
table.code .c1 { color: #959077 } /* Comment.Single */
table.code .cs { color: #959077 } /* Comment.Special */
table.code .gd { color: #FF4689 } /* Generic.Deleted */
table.code .ge { color: #F8F8F2; font-style: italic } /* Generic.Emph */
table.code .ges { color: #F8F8F2; font-weight: bold; font-style: italic } /* Generic.EmphStrong */
table.code .gr { color: #F8F8F2 } /* Generic.Error */
table.code .gh { color: #F8F8F2 } /* Generic.Heading */
table.code .gi { color: #A6E22E } /* Generic.Inserted */
table.code .go { color: #66D9EF } /* Generic.Output */
table.code .gp { color: #FF4689; font-weight: bold } /* Generic.Prompt */
table.code .gs { color: #F8F8F2; font-weight: bold } /* Generic.Strong */
table.code .gu { color: #959077 } /* Generic.Subheading */
table.code .gt { color: #F8F8F2 } /* Generic.Traceback */
table.code .kc { color: #66D9EF } /* Keyword.Constant */
table.code .kd { color: #66D9EF } /* Keyword.Declaration */
table.code .kn { color: #FF4689 } /* Keyword.Namespace */
table.code .kp { color: #66D9EF } /* Keyword.Pseudo */
table.code .kr { color: #66D9EF } /* Keyword.Reserved */
table.code .kt { color: #66D9EF } /* Keyword.Type */
table.code .ld { color: #E6DB74 } /* Literal.Date */
table.code .m { color: #AE81FF } /* Literal.Number */
table.code .s { color: #E6DB74 } /* Literal.String */
table.code .na { color: #A6E22E } /* Name.Attribute */
table.code .nb { color: #F8F8F2 } /* Name.Builtin */
table.code .nc { color: #A6E22E } /* Name.Class */
table.code .no { color: #66D9EF } /* Name.Constant */
table.code .nd { color: #A6E22E } /* Name.Decorator */
table.code .ni { color: #F8F8F2 } /* Name.Entity */
table.code .ne { color: #A6E22E } /* Name.Exception */
table.code .nf { color: #A6E22E } /* Name.Function */
table.code .nl { color: #F8F8F2 } /* Name.Label */
table.code .nn { color: #F8F8F2 } /* Name.Namespace */
table.code .nx { color: #A6E22E } /* Name.Other */
table.code .py { color: #F8F8F2 } /* Name.Property */
table.code .nt { color: #FF4689 } /* Name.Tag */
table.code .nv { color: #F8F8F2 } /* Name.Variable */
table.code .ow { color: #FF4689 } /* Operator.Word */
table.code .pm { color: #F8F8F2 } /* Punctuation.Marker */
table.code .w { color: #F8F8F2 } /* Text.Whitespace */
table.code .mb { color: #AE81FF } /* Literal.Number.Bin */
table.code .mf { color: #AE81FF } /* Literal.Number.Float */
table.code .mh { color: #AE81FF } /* Literal.Number.Hex */
table.code .mi { color: #AE81FF } /* Literal.Number.Integer */
table.code .mo { color: #AE81FF } /* Literal.Number.Oct */
table.code .sa { color: #E6DB74 } /* Literal.String.Affix */
table.code .sb { color: #E6DB74 } /* Literal.String.Backtick */
table.code .sc { color: #E6DB74 } /* Literal.String.Char */
table.code .dl { color: #E6DB74 } /* Literal.String.Delimiter */
table.code .sd { color: #E6DB74 } /* Literal.String.Doc */
table.code .s2 { color: #E6DB74 } /* Literal.String.Double */
table.code .se { color: #AE81FF } /* Literal.String.Escape */
table.code .sh { color: #E6DB74 } /* Literal.String.Heredoc */
table.code .si { color: #E6DB74 } /* Literal.String.Interpol */
table.code .sx { color: #E6DB74 } /* Literal.String.Other */
table.code .sr { color: #E6DB74 } /* Literal.String.Regex */
table.code .s1 { color: #E6DB74 } /* Literal.String.Single */
table.code .ss { color: #E6DB74 } /* Literal.String.Symbol */
table.code .bp { color: #F8F8F2 } /* Name.Builtin.Pseudo */
table.code .fm { color: #A6E22E } /* Name.Function.Magic */
table.code .vc { color: #F8F8F2 } /* Name.Variable.Class */
table.code .vg { color: #F8F8F2 } /* Name.Variable.Global */
table.code .vi { color: #F8F8F2 } /* Name.Variable.Instance */
table.code .vm { color: #F8F8F2 } /* Name.Variable.Magic */
table.code .il { color: #AE81FF } /* Literal.Number.Integer.Long */
table.code{background:#1f2124}}"#;
