// E7-10: the 插话 the fake node received must be my 批注: the file, the quoted paragraph and what I wrote.
const r = http.post(CTL + '/steers', { headers: { 'Content-Type': 'application/json' }, body: '{}' })
if (!r.ok) throw new Error('bench /steers answered ' + r.status + ': ' + r.body)
const texts = json(r.body).texts
const hit = texts.filter(function (t) { return t.indexOf('【批注】') >= 0 && t.indexOf('notes.md') >= 0 && t.indexOf('本周完成了看文件的演示稿') >= 0 && t.indexOf('这段改成按周写') >= 0 })
if (!hit.length) throw new Error('no 批注 reached the node; steers: ' + JSON.stringify(texts))
output.steer = hit[0]
