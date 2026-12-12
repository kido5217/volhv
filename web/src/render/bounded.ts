// Bounded output caches (design D5): rendered SVG strings are heavy, so both
// the engine cache ("lang\u0000source" → sanitized output) and the committed
// HTML memo (text key → serialized pre-hydration HTML) are capacity-bounded
// with oldest-first eviction. LRU order: a get renews recency, so blocks a
// user can still see never evict under streaming churn; an evicted entry may
// legitimately re-run its engine (the spec allows exactly this exception).
// The NUL delimiter in composite keys is load-bearing — bare concatenation
// aliases `a`+`bc` with `ab`+`c`.

export class BoundedMap<V> {
  private readonly map = new Map<string, V>();

  constructor(private readonly capacity: number) {}

  get(key: string): V | undefined {
    const v = this.map.get(key);
    if (v === undefined) return undefined;
    // Renew recency: delete+set moves the key to the young end.
    this.map.delete(key);
    this.map.set(key, v);
    return v;
  }

  set(key: string, value: V): void {
    if (this.map.has(key)) this.map.delete(key);
    this.map.set(key, value);
    while (this.map.size > this.capacity) {
      const oldest = this.map.keys().next().value as string | undefined;
      if (oldest === undefined) break;
      this.map.delete(oldest);
    }
  }

  get size(): number {
    return this.map.size;
  }

  clear(): void {
    this.map.clear();
  }
}
