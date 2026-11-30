// Offline queue: actions made without a connection (commands, quote edits,
// verse picks) are kept in localStorage and sent, in order, when the phone
// is back online. Commands get their expiry from the server when they are
// sent, so a late pause still lasts as long as asked.

export function isNetworkError(err) {
  if (!err) return false;
  const msg = String(err.message ?? err);
  return err.name === 'TypeError' || /failed to fetch|fetch failed|network|load failed|offline/i.test(msg);
}

export function createQueue({ storage, key = 'blockit.queue', send, now = () => Date.now() }) {
  const listeners = new Set();
  const load = () => {
    try {
      const v = JSON.parse(storage.getItem(key) ?? '[]');
      return Array.isArray(v) ? v : [];
    } catch {
      return [];
    }
  };
  const save = (items) => {
    storage.setItem(key, JSON.stringify(items));
    for (const l of listeners) l(items);
  };
  let flushing = null;

  return {
    items: load,
    onChange(fn) {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    add(op, label) {
      const item = { id: `${now()}-${Math.random().toString(36).slice(2, 8)}`, at: now(), label, op };
      save([...load(), item]);
      return item;
    },
    remove(id) {
      save(load().filter((i) => i.id !== id));
    },
    // Sends queued items in order. Stops at the first network error (still
    // offline); a server refusal drops that item and reports it.
    flush(onRefused = () => {}) {
      if (flushing) return flushing;
      flushing = (async () => {
        let sent = 0;
        for (;;) {
          const [first] = load();
          if (!first) break;
          try {
            await send(first.op);
            sent++;
          } catch (e) {
            if (isNetworkError(e)) break;
            onRefused(first, e);
          }
          save(load().filter((i) => i.id !== first.id));
        }
        return sent;
      })().finally(() => {
        flushing = null;
      });
      return flushing;
    },
  };
}

export function memoryStorage() {
  const m = new Map();
  return {
    getItem: (k) => (m.has(k) ? m.get(k) : null),
    setItem: (k, v) => void m.set(k, String(v)),
    removeItem: (k) => void m.delete(k),
  };
}
