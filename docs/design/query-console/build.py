# Builds mockup.html. Illustrative data only; not product code.
CSS = """
*{box-sizing:border-box;margin:0;padding:0}
body{font-family:Inter,system-ui,sans-serif;background:#e2e8f0;color:#0f172a;font-size:13px}
.screen{width:1280px;background:#f8fafc;margin-bottom:40px;padding-bottom:20px}
.cap{background:#0f172a;color:#fff;padding:9px 24px;font-size:13px}.cap b{color:#a5b4fc;margin-right:8px}
.top{background:#fff;border-bottom:1px solid #e2e8f0;padding:12px 24px;display:flex;justify-content:space-between;align-items:center}
.logo{font-weight:700;font-size:18px}.muted{color:#64748b}.small{font-size:11px}
.nav{display:flex;gap:8px;padding:14px 24px}.tab{border:1px solid #cbd5e1;background:#fff;border-radius:6px;padding:5px 11px;font-weight:500;color:#334155}
.tab.on{background:#4f46e5;border-color:#4f46e5;color:#fff}
.card{background:#fff;border:1px solid #e2e8f0;border-radius:8px;margin:0 24px;display:flex;min-height:600px;position:relative}
.side{width:250px;border-right:1px solid #e2e8f0;padding:12px;flex:none}
.main{flex:1;min-width:0;padding:12px 14px;display:flex;flex-direction:column;gap:10px}
.input,.sel{border:1px solid #cbd5e1;border-radius:6px;padding:6px 10px;background:#fff;color:#334155}
.input{width:100%;color:#94a3b8;margin:8px 0}
.tree div{padding:3px 4px;white-space:nowrap;display:flex;justify-content:space-between;border-radius:4px}
.tree .col{padding-left:22px;font-family:ui-monospace,monospace;font-size:12px}.tree .t{font-weight:600}
.tree .hov{background:#eef2ff;color:#3730a3}.tree .lock{color:#94a3b8}.ty{color:#94a3b8;font-size:10px}
.bar{display:flex;gap:8px;align-items:center}.sp{flex:1}
.btn{border:1px solid #cbd5e1;background:#fff;border-radius:6px;padding:6px 12px;font-weight:500;color:#334155;white-space:nowrap}
.btn.p{background:#4f46e5;border-color:#4f46e5;color:#fff;font-weight:600}.btn.d{border-color:#fca5a5;color:#b91c1c}
kbd{font:11px ui-monospace,monospace;opacity:.75;margin-left:6px}
.ed{background:#0f172a;border-radius:6px;padding:10px 0;font:13px/21px ui-monospace,monospace;color:#e2e8f0;position:relative}
.ln{display:flex;white-space:pre}.ln i{width:40px;text-align:right;padding-right:12px;color:#475569;font-style:normal;flex:none}
.ln.err{background:#450a0a}.ln.err i{color:#fca5a5}.sq{border-bottom:2px wavy #f87171;text-decoration:underline wavy #f87171}
.k{color:#a5b4fc}.s{color:#86efac}.n{color:#fcd34d}.c{color:#64748b}.hl{background:#334155}
.caret{border-left:2px solid #fff;margin-left:1px}
.pop{position:absolute;background:#fff;color:#0f172a;border:1px solid #cbd5e1;border-radius:6px;box-shadow:0 8px 24px #0004;width:300px;font-size:12px;z-index:3}
.pop div{padding:5px 10px;display:flex;justify-content:space-between}.pop div.on{background:#eef2ff}
.esc{color:#94a3b8;font-size:11px;text-align:right}
table{width:100%;border-collapse:collapse;font:12px ui-monospace,monospace}
th{background:#f8fafc;text-align:left;padding:6px 10px;border-bottom:1px solid #e2e8f0;font-family:Inter,system-ui}
th span{display:block;font:10px ui-monospace,monospace;color:#64748b}
td{padding:5px 10px;border-bottom:1px solid #f1f5f9;white-space:nowrap}td.null{color:#94a3b8;font-style:italic}td.pick{outline:2px solid #4f46e5;outline-offset:-2px}
.grid{border:1px solid #e2e8f0;border-radius:6px;overflow:hidden}
.badge{border-radius:4px;padding:2px 8px;font-weight:600;font-size:11px}
.ok{background:#dcfce7;color:#166534}.warn{background:#fef3c7;color:#92400e}.bad{background:#fee2e2;color:#991b1b}.gray{background:#f1f5f9;color:#475569}
.state{border:1px dashed #cbd5e1;border-radius:6px;padding:52px;text-align:center}
.alert{border:1px solid #fecaca;background:#fef2f2;border-radius:6px;padding:11px 14px;color:#991b1b;line-height:21px}
.spin{width:26px;height:26px;border:3px solid #e2e8f0;border-top-color:#4f46e5;border-radius:50%;margin:0 auto 12px}
.drawer{position:absolute;right:0;top:0;bottom:0;width:430px;background:#fff;border-left:1px solid #cbd5e1;box-shadow:-12px 0 28px #0002;padding:14px;z-index:2;border-radius:0 8px 8px 0}
.item{border:1px solid #e2e8f0;border-radius:6px;padding:9px 11px;margin-bottom:8px}.item.on{border-color:#6366f1;background:#eef2ff}
.item code{display:block;font:11px ui-monospace,monospace;color:#334155;margin:5px 0;white-space:nowrap;overflow:hidden}
.row{display:flex;justify-content:space-between;align-items:center;gap:8px}
.shade{position:absolute;inset:0;background:#0f172a66;z-index:4;border-radius:8px}
.modal{position:absolute;left:470px;top:110px;width:420px;background:#fff;border-radius:8px;padding:18px;z-index:5;box-shadow:0 20px 50px #0006}
.modal label{display:block;font-weight:600;font-size:12px;margin-top:12px}.modal .input{color:#0f172a;margin:4px 0 0}
"""
def K(s): return f'<span class="k">{s}</span>'
def ed(lines, err=None, extra="", hint=True):
    body = "".join(f'<div class="ln{" err" if i==err else ""}"><i>{i}</i><span>{l}</span></div>' for i,l in enumerate(lines,1))
    h = '<div class="esc">Press Esc then Tab to leave the editor</div>' if hint else ""
    return f'<div class="ed">{body}{extra}</div>{h}'
SQL = [f'{K("SELECT")} c.customer_state,', f'       {K("COUNT")}(*) {K("AS")} total_orders,',
       f'       {K("ROUND")}({K("SUM")}(o.price), <span class="n">2</span>) {K("AS")} revenue',
       f'{K("FROM")} public.orders o', f'{K("JOIN")} public.customers c {K("ON")} c.customer_id = o.customer_id',
       f'{K("GROUP BY")} c.customer_state', f'{K("ORDER BY")} revenue {K("DESC")};']
def tree():
    col = lambda n,t,c="": f'<div class="col {c}"><span>{n}</span><span class="ty">{t}</span></div>'
    return ('<div class="side"><div class="bar"><b>Schema</b><span class="sp"></span><span class="muted small">3 tables</span></div>'
      '<div class="input">Search tables and columns…</div><div class="tree"><div class="muted small">public</div>'
      '<div class="t hov"><span>▾ orders</span><span class="ty">click to insert</span></div>'
      + col("order_id 🔑","text")+col("customer_id","text")+col("price","numeric")+col("freight_value","numeric")+col("ordered_at","timestamp")+
      '<div class="t"><span>▾ customers</span><span class="ty">99,441 rows</span></div>'
      + col("customer_id 🔑","text")+col("customer_city","text")+col("customer_state","text")+
      '<div class="t lock"><span>🔒 salaries</span><span class="ty">not available</span></div></div></div>')
def bar(run='Run <kbd>Ctrl+↵</kbd>', btn=None):
    main = btn or f'<span class="btn p">{run}</span>'
    return (f'<div class="bar"><span class="sel">● warehouse (PostgreSQL) ▾</span><span class="sp"></span>'
            f'<span class="btn">History</span><span class="btn">Saved queries</span><span class="btn">Save <kbd>Ctrl+S</kbd></span>'
            f'<span class="sel">Limit 1,000 ▾</span><span class="btn">Options ▾</span>{main}</div>')
def table(pick=False):
    rows=[("SP","41,746","5,202,955.05"),("RJ","12,852","1,824,092.67"),("MG","11,635","1,585,308.03"),("RS","5,466","750,304.02"),("PR","5,045","683,083.76"),(None,"12","1,204.50")]
    tr=""
    for i,(a,b,c) in enumerate(rows):
        a1 = f'<td class="null">NULL</td>' if a is None else f"<td>{a}</td>"
        tr+=f'<tr>{a1}<td>{b}</td><td class="{"pick" if pick and i==1 else ""}">{c}</td></tr>'
    return ('<div class="grid"><table><tr><th>customer_state<span>Utf8</span></th><th>total_orders<span>Int64</span></th><th>revenue ▼<span>Decimal128</span></th></tr>'+tr+'</table></div>')
def meta(left, right='<span class="btn">Copy</span><span class="btn">Download CSV</span>'):
    return f'<div class="bar">{left}<span class="sp"></span>{right}</div>'
def pager(t): return f'<div class="bar muted small"><span>{t}</span><span class="sp"></span><span class="btn">‹ Prev</span><span class="btn">Next ›</span></div>'
def screen(i, title, note, main, over=""):
    tab=lambda t: f'<span class="tab{" on" if t=="Query Console" else ""}">{t}</span>'
    nav="".join(map(tab,["Connectors","Sync Pipelines","Query Console","BI Studio","Dashboards"]))+'<span style="width:1px;background:#cbd5e1;margin:3px 4px"></span>'+"".join(map(tab,["Schedules","Lineage","Activity"]))
    return (f'<div class="screen" id="s{i}"><div class="cap"><b>{title}</b>{note} · illustrative data</div>'
            f'<div class="top"><span class="logo">Calma</span><span class="muted">● healthy &nbsp; editor@example.com &nbsp; editor</span></div>'
            f'<div class="nav">{nav}</div><div class="card">{tree()}<div class="main">{main}</div>{over}</div></div>')
auto = ('<div class="pop" style="left:170px;top:137px">'+"".join(f'<div class="{"on" if i==0 else ""}"><span>{n}</span><span class="ty">{t}</span></div>' for i,(n,t) in enumerate([("customer_city","text · customers"),("customer_id","text · customers"),("customer_state","text · customers")]))+'</div>')
acl = SQL[:5]+[f'{K("GROUP BY")} c.customer_<span class="caret"></span>', SQL[6]]
S=[]
S.append(screen(1,"1 · Write and run","Schema browser, highlighting, autocomplete that knows the alias (QC-1)",
  bar()+ed(acl,extra=auto)+meta('<span class="badge ok">Success</span><b>27 rows</b><span class="muted">· 214 ms</span>')+table()+pager("Rows 1–27 of 27")))
sel = SQL[:5]+[SQL[5],SQL[6],'', f'<span class="hl">{K("SELECT")} {K("COUNT")}(*) {K("FROM")} public.orders</span>']
S.append(screen(2,"2 · Running a selection","Only the selected statement runs; Cancel says what it really does (FR-5, FR-6)",
  bar(btn='<span class="btn d">■ Cancel</span>')+ed(sel)+'<div class="state"><div class="spin"></div><b>Running selection… 00:07</b><p class="muted" style="margin-top:6px">Cancel stops waiting. The database stops the query after 30 s at the latest.</p></div>'))
bad = SQL[:3]+[f'<span class="sq k">FORM</span> public.orders o']+SQL[4:]
S.append(screen(3,"3 · Error at its position","The line is marked and the server message is kept unchanged (FR-8)",
  bar()+ed(bad,err=4)+'<div class="alert" role="alert"><span class="badge bad">QUERY_NOT_READ_ONLY</span>&nbsp; SQL could not be parsed in PostgreSQL dialect: sql parser error: Expected: end of statement, found: FORM at Line: 4, Column: 1<br><b>Marked at line 4, column 1.</b> Your text is kept.</div>'))
def orders_table():
    rows=[("e481f51c","9ef432eb","149.90","13.29","2026-12-01 10:56"),("53cdb2fc","b0830fb4","118.70","22.76","2026-12-01 11:02"),("47770eb9","41ce2a54","89.99","12.34","2026-12-01 11:19"),("949d5b44","f8819746","45.00","8.72","2026-12-01 11:40"),("ad21c59c","8ab97904","19.90","7.39","2026-12-01 12:03"),("a4591c26","503740e9","14.90","27.36","2026-12-01 12:15")]
    tr="".join("<tr>"+"".join(f'<td class="{"pick" if i==1 and j==2 else ""}">{v}</td>' for j,v in enumerate(r))+"</tr>" for i,r in enumerate(rows))
    head="".join(f"<th>{n}<span>{t}</span></th>" for n,t in [("order_id","Utf8"),("customer_id","Utf8"),("price ▼","Decimal128"),("freight_value","Decimal128"),("ordered_at","Timestamp")])
    return f'<div class="grid"><table><tr>{head}</tr>{tr}</table></div>'
pop = '<div class="pop" style="left:600px;top:322px;width:250px;padding:10px"><b>price</b> <span class="ty">Decimal128</span><p style="font-family:monospace;margin:6px 0 10px">118.70</p><span class="btn">Copy value</span></div>'
S.append(screen(4,"4 · Large result","Limit shown clearly, pages of 100, sort covers loaded rows, cell value on click (FR-9 to FR-11)",
  bar(run='Run <kbd>Ctrl+↵</kbd>').replace("Limit 1,000","Limit 50,000")+ed([f'{K("SELECT")} * {K("FROM")} public.orders;'])+
  '<div class="alert" style="background:#fffbeb;border-color:#fde68a;color:#92400e">Showing the first <b>50,000</b> rows. More rows exist. Sorting and download cover <b>loaded rows only</b>.</div>'+
  meta('<span class="badge warn">Truncated</span><b>50,000 rows</b><span class="muted">· 3.8 s</span>')+orders_table()+pager("Rows 1–100 of 50,000 (loaded)")+pop))
def hist(st,cls,who,sql,info,on=""):
    return f'<div class="item {on}"><div class="row"><span class="badge {cls}">{st}</span><span class="muted small">{who}</span></div><code>{sql}</code><span class="muted small">{info}</span></div>'
h=('<div class="drawer"><div class="row"><b>Query history</b><span class="muted">✕</span></div><div class="bar" style="margin:10px 0"><span class="sel">All connectors ▾</span><span class="sel">All statuses ▾</span></div>'
   +hist("success","ok","today 14:02 · 214 ms","SELECT c.customer_state, COUNT(*) AS total_orders …","warehouse · 27 rows","on")
   +hist("rejected","bad","today 13:58","DELETE FROM public.orders","warehouse · QUERY_NOT_READ_ONLY")
   +hist("failed","bad","today 13:51 · 30.0 s","SELECT * FROM public.orders o, public.orders p","warehouse · QUERY_TIMEOUT")
   +hist("abandoned","gray","yesterday 17:20","SELECT pg_sleep(60)","warehouse · closed before it finished")
   +'<p class="muted small">Choosing an entry loads the SQL. It does not run it.<br>Kept 90 days. Only you and admins can see this.</p></div>')
S.append(screen(5,"5 · History","Every run is recorded, including rejected ones; results are never stored (QC-2, FR-13 to FR-16)",bar()+ed(SQL)+meta('<b>27 rows</b><span class="muted">· 214 ms</span>')+table(),h))
def sq(n,d,o,on=""):
    return f'<div class="item {on}"><div class="row"><b>{n}</b><span class="muted small">{o}</span></div><span class="muted small">{d}</span></div>'
m=('<div class="drawer"><div class="row"><b>Saved queries</b><span class="muted">✕</span></div><div class="input">Search by name…</div>'
   +sq("Revenue per state","Monthly check for the sales report · warehouse","you · v3","on")+sq("Orders without customer","Data quality check after each sync · warehouse","admin · v1")+sq("Daily order count","No description · connector removed","rina · v2")
   +'<p class="muted small">All editors can open and run. Only the owner or an admin can change or delete.</p></div>')
S.append(screen(6,"6 · Saved queries","Name and description document why a query exists (QC-2, FR-17 to FR-19)",bar()+ed(SQL),m))
dlg=('<div class="shade"></div><div class="modal"><b style="font-size:15px">Save query</b><label>Name *</label><div class="input">Revenue per state</div><label>Description</label><div class="input" style="height:64px">Monthly check for the sales report</div><label>Connector</label><div class="input">warehouse (PostgreSQL)</div><div class="row" style="margin-top:16px;justify-content:flex-end"><span class="btn">Cancel</span><span class="btn p">Save</span></div></div>')
S.append(screen(7,"7 · Save dialog","Ctrl+S (QC-2, FR-17)",bar()+ed(SQL),dlg))
open("mockup.html","w").write(f'<!doctype html><meta charset="utf-8"><title>Calma Query Console mockups</title><style>{CSS}</style>'+"".join(S))
