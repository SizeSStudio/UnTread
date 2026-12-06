// POST to the bench's control port (../hub.ts). ROUTE: /reply, /send-card, /offline, /later …; BODY: a JSON string.
const r = http.post(CTL + ROUTE, { headers: { 'Content-Type': 'application/json' }, body: typeof BODY === 'undefined' ? '{}' : BODY })
if (!r.ok) throw new Error('bench ' + ROUTE + ' answered ' + r.status + ': ' + r.body)
output.bench = json(r.body)
