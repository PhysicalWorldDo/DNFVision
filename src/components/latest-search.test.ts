import { expect, test, vi } from 'vitest';
import { LatestSearch } from './latest-search';

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

test('editing a query invalidates a pending search success and its completion callback', async () => {
  const search = new LatestSearch();
  const old = deferred<string>();
  const handlers = { success: vi.fn(), error: vi.fn(), settled: vi.fn() };
  const pending = search.run(() => old.promise, handlers);
  search.invalidate();
  old.resolve('old query hits');
  await pending;
  expect(handlers.success).not.toHaveBeenCalled();
  expect(handlers.error).not.toHaveBeenCalled();
  expect(handlers.settled).not.toHaveBeenCalled();
});

test('an invalidated failure cannot replace the new query error or searching state', async () => {
  const search = new LatestSearch();
  const old = deferred<string>();
  const handlers = { success: vi.fn(), error: vi.fn(), settled: vi.fn() };
  const pending = search.run(() => old.promise, handlers);
  search.invalidate();
  old.reject(new Error('old query failed'));
  await pending;
  expect(handlers.error).not.toHaveBeenCalled();
  expect(handlers.settled).not.toHaveBeenCalled();
});

test('a new search publishes its result while an older response arriving last is ignored', async () => {
  const search = new LatestSearch();
  const old = deferred<string>();
  const results: string[] = [];
  const settled = vi.fn();
  const handlers = { success: (result: string) => results.push(result), error: vi.fn(), settled };
  const pending = search.run(() => old.promise, handlers);
  search.invalidate();
  await search.run(async () => 'new query hits', handlers);
  old.resolve('old query hits');
  await pending;
  expect(results).toEqual(['new query hits']);
  expect(settled).toHaveBeenCalledTimes(1);
});
