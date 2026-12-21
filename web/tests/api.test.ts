import { describe, expect, it, vi } from 'vitest';
import { api, ApiError, ask, message, upload, type Stage } from '../src/lib/api';
import { json, page, refusal, server } from './server';

const stream = (...chunks: string[]) =>
  new Response(
    new ReadableStream({
      start(controller) {
        for (const chunk of chunks) controller.enqueue(new TextEncoder().encode(chunk));
        controller.close();
      },
    }),
  );
const event = (name: string, data: unknown) => `event: ${name}\ndata: ${JSON.stringify(data)}\n\n`;
const ASK = 'POST /api/conversations/c/messages';

describe('api', () => {
  it('sends JSON and reads JSON, or nothing for 204', async () => {
    const s = server({ 'POST /api/notebooks': { id: 'n' }, 'DELETE /api/notebooks/n': undefined });
    expect(await api('POST', '/api/notebooks', { name: 'Biology' })).toEqual({ id: 'n' });
    expect(await api('DELETE', '/api/notebooks/n')).toBeUndefined();
    expect(s.sent('POST /api/notebooks')).toEqual([{ name: 'Biology' }]);
  });

  it('turns a refusal into an error with when to try again', async () => {
    page('/');
    const later = {
      code: 'rate_limited',
      message: 'Limit reached.',
      retryable: true,
      retry_at: '2030-01-02T03:04:05Z',
    };
    server({ 'GET /a': () => json(later, 429) });
    const error = await api('GET', '/a').catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect(error).toMatchObject({ code: 'rate_limited', retryable: true, retryAt: later.retry_at });
    expect(message(error)).toContain('Limit reached. You can use it again at');
    server({ 'GET /a': () => json({ ...later, retry_at: new Date().toISOString() }, 429) });
    await expect(api('GET', '/a')).rejects.toThrow('use it again at');
  });

  it('sends a signed-out visitor to sign in, but not from the sign-in page', async () => {
    const assign = page('/notebook');
    server({ 'GET /a': refusal('Sign in.', 401) });
    await expect(api('GET', '/a')).rejects.toThrow('Sign in.');
    expect(assign).toHaveBeenCalledWith('/signin');
    const stay = page('/signin');
    await expect(api('GET', '/a')).rejects.toThrow();
    expect(stay).not.toHaveBeenCalled();
  });

  it('copes with a reply that is not ours, or no reply', async () => {
    server({
      'GET /big': () => new Response('<html>', { status: 413 }),
      'GET /odd': () => new Response('', { status: 500 }),
    });
    await expect(api('GET', '/big')).rejects.toThrow('too large');
    await expect(api('GET', '/odd')).rejects.toThrow('Something went wrong.');
    vi.stubGlobal('fetch', () => Promise.reject(new TypeError('offline')));
    await expect(api('GET', '/a')).rejects.toMatchObject({ code: 'unavailable', retryable: true });
    expect(message('not an error')).toBe('Something went wrong.');
  });

  it('uploads a file under its name', async () => {
    const s = server({ 'POST /api/notebooks/n/sources?filename=a%20b.txt': { id: 'f' } });
    expect(await upload('n', new File(['x'], 'a b.txt'))).toEqual({ id: 'f' });
    expect(s.sent('POST /api/notebooks/n/sources?filename=a%20b.txt')).toHaveLength(1);
  });
});

describe('ask', () => {
  it('reports progress and returns the result, however the stream is cut', async () => {
    const whole = event('progress', { stage: 'reading', count: 3 }) + event('result', { messages: [{ id: 'm' }] });
    const cut = whole.indexOf('event: result');
    for (const chunks of [
      [whole.slice(0, 7), whole.slice(7, cut), 'ignored\n\n', whole.slice(cut)],
      [whole.slice(0, 9), whole.slice(9)],
    ]) {
      server({ [ASK]: () => stream(...chunks) });
      const seen: Stage[] = [];
      expect(await ask('c', 'why?', (p) => seen.push(p))).toEqual([{ id: 'm' }]);
      expect(seen).toEqual([{ stage: 'reading', count: 3 }]);
    }
  });

  it('throws what the stream reports, and says when it drops', async () => {
    server({ [ASK]: () => stream(event('error', { code: 'unverified', message: 'Could not verify.' })) });
    await expect(ask('c', 'q', () => {})).rejects.toThrow('Could not verify.');
    server({ [ASK]: () => stream(event('progress', { stage: 'search', count: null })) });
    await expect(ask('c', 'q', () => {})).rejects.toThrow('The connection dropped');
    server({ [ASK]: () => new Response(new ReadableStream({ pull: (c) => c.error(new Error('cut')) })) });
    await expect(ask('c', 'q', () => {})).rejects.toThrow('The connection dropped');
    server({ [ASK]: () => new Response(null) });
    await expect(ask('c', 'q', () => {})).rejects.toThrow('The connection dropped.');
  });
});
