// Keeps the page itself for when there's no connection, and plays books kept on this device.
const PAGE='rs-page-VERSION',BOOKS='rs-books',root=new URL(self.registration.scope).pathname.replace(/\/$/,'');
self.addEventListener('install',e=>e.waitUntil(caches.open(PAGE).then(async c=>{const r=await fetch(root+'/',{cache:'no-cache'});if(r.ok)await c.put(root+'/',r)}).then(()=>self.skipWaiting())));
self.addEventListener('activate',e=>e.waitUntil(caches.keys().then(k=>Promise.all(k.filter(n=>n.startsWith('rs-page-')&&n!==PAGE).map(n=>caches.delete(n)))).then(()=>self.clients.claim())));
self.addEventListener('fetch',e=>{const r=e.request,u=new URL(r.url);if(r.method!=='GET'||u.origin!==location.origin||!u.pathname.startsWith(root+'/'))return;const p=u.pathname.slice(root.length);
if(p.startsWith('/offline/'))e.respondWith(kept(r,u));else if(r.mode==='navigate'&&(p==='/'||p==='/login')&&!u.search)e.respondWith(page(r));else if(p.startsWith('/web/'))e.respondWith(asset(r))});
/// The newest page if the server answers in time, or else the one from last time.
async function page(r){const c=await caches.open(PAGE),old=await c.match(root+'/'),get=fetch(r).then(x=>{if(x.ok&&!x.redirected)c.put(root+'/',x.clone());return x});get.catch(()=>{});if(!old)return get;return Promise.race([get.then(x=>x.status>501?old:x),new Promise(ok=>setTimeout(ok,4000,old))]).catch(()=>old)}
async function asset(r){const c=await caches.open(PAGE),old=await c.match(r);if(old)return old;const x=await fetch(r);if(x.ok)c.put(r,x.clone());return x}
/// Books are kept in pieces, so jumping to a place never means reading a whole file.
async function kept(r,u){const c=await caches.open(BOOKS),key=u.pathname,one=await c.match(key);if(one)return one;const first=await c.match(key+'/0');if(!first)return new Response('',{status:404});
const size=+first.headers.get('x-size'),step=+first.headers.get('x-piece'),type=first.headers.get('content-type'),m=/^bytes=(\d*)-(\d*)$/.exec(r.headers.get('range')||'');let a=0,z=size-1;if(m&&(m[1]||m[2])){if(m[1]){a=+m[1];if(m[2])z=Math.min(z,+m[2])}else a=Math.max(0,size-m[2])}
if(a>=size||a>z)return new Response('',{status:416,headers:{'content-range':'bytes */'+size}});let at=a;
const body=new ReadableStream({async pull(k){if(at>z)return k.close();const n=Math.floor(at/step),p=await c.match(key+'/'+n);if(!p)return k.error(Error('A piece of this book is missing'));const b=new Uint8Array(await p.arrayBuffer()),from=at-n*step,to=Math.min(b.length,z-n*step+1);if(to<=from)return k.error(Error('A piece of this book is damaged'));k.enqueue(b.subarray(from,to));at=n*step+to}},{highWaterMark:1});
return new Response(body,{status:m?206:200,headers:{'content-type':type,'accept-ranges':'bytes','content-length':String(z-a+1),...(m?{'content-range':`bytes ${a}-${z}/${size}`}:{})}})}
