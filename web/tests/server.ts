// A stand-in for the services: fetch answers from a table of routes and records what was sent.
import { vi } from 'vitest';

export const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

export const refusal =
  (message: string, status = 409, code = 'conflict') =>
  () =>
    json({ code, message }, status);

type Route = unknown;

/** A route that answers with a promise is waited for, so a test can hold a reply back. */
async function reply(route: Route, body: unknown): Promise<Response> {
  const out: unknown = await (typeof route === 'function' ? (route as (b: unknown) => unknown)(body) : route);
  if (out instanceof Response) return out;
  return out === undefined ? new Response(null, { status: 204 }) : json(out);
}

/** A reply held back until the test sends it, so that replies can arrive out of order. */
export function held() {
  const { promise, resolve } = Promise.withResolvers<Response>();
  return { route: () => promise, send: (body: unknown) => resolve(json(body)) };
}

export function server(routes: Record<string, Route>) {
  const calls: { key: string; body: unknown }[] = [];
  vi.stubGlobal('fetch', async (path: string, init: RequestInit = {}) => {
    const key = `${init.method ?? 'GET'} ${path}`;
    const body: unknown = typeof init.body === 'string' ? JSON.parse(init.body) : init.body;
    calls.push({ key, body });
    const route = key in routes ? routes[key] : refusal(`no route ${key}`, 404, 'not_found');
    return reply(route, body);
  });
  const sent = (key: string) => calls.filter((c) => c.key === key).map((c) => c.body);
  return { routes, sent };
}

/** A page at this address, which records where it was sent. */
export function page(path: string) {
  const url = new URL(path, 'https://localhost');
  const assign = vi.fn();
  vi.stubGlobal('location', { pathname: url.pathname, search: url.search, assign });
  return assign;
}

export function dialogs(answer: { confirm?: boolean; prompt?: string | null }) {
  vi.stubGlobal('confirm', () => answer.confirm ?? true);
  vi.stubGlobal('prompt', () => answer.prompt ?? null);
}
