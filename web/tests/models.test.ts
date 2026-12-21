import { fireEvent, render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import Admin from '../src/components/Admin.svelte';
import ModelForm from '../src/components/ModelForm.svelte';
import Settings from '../src/components/Settings.svelte';
import { dialogs, page, refusal, server } from './server';
import { press, shown, type } from './ui';

const saved = {
  id: 'm',
  name: 'Mine',
  base_url: 'https://a.example/v1',
  model: 'x',
  context_size: 8000,
  capabilities: { vision: false, reasoning: false },
  has_key: true,
  revision: 2,
};

describe('the model form', () => {
  const form = (over = {}) => {
    const save = vi.fn(() => Promise.resolve());
    const cancel = vi.fn();
    render(ModelForm, { model: saved, notice: 'Sent to this model.', save, cancel, ...over });
    return { save, cancel };
  };

  it('keeps the stored key unless it is replaced or removed', async () => {
    const { save, cancel } = form();
    await press('Save');
    await fireEvent.click(screen.getByLabelText('Reads images'));
    await type(/^Key/, 'sk-new');
    await press('Save');
    await fireEvent.click(screen.getByLabelText('Remove the stored key'));
    await press('Save');
    await press('Cancel');
    const sent = (save.mock.calls as unknown[][]).map(([input]) => (input as { key?: string }).key);
    expect(sent).toEqual([undefined, 'sk-new', '']);
    expect(cancel).toHaveBeenCalled();
  });

  it('asks for the key again when the URL changes, and warns about localhost', async () => {
    const { save } = form();
    await type('URL', 'http://localhost:11434/v1');
    await shown(/your computer is host.docker.internal/);
    await press('Save');
    expect(save).not.toHaveBeenCalled();
  });

  it('opens the folded details when something in them is wrong, and shows a refusal', async () => {
    const save = vi.fn(() => Promise.reject(new Error('The model rejected the key.')));
    form({ model: { name: 'N' }, simple: true, save });
    await type(/^Key/, 'k');
    await press('Save');
    expect(screen.getByRole('group').hasAttribute('open')).toBe(true);
    await type('URL', 'https://a.example/v1');
    await type('Model', 'x');
    await type('Context size in tokens', '8000');
    await press('Save');
    await shown('The model rejected the key.');
  });
});

describe('settings', () => {
  const routes = () =>
    server({
      'GET /api/auth/me': { id: 'a', email: 'me@example.com', is_admin: false },
      'GET /api/endpoints': { models: [saved], shared: { name: 'Shared', model: 's' }, choice: 'shared' },
      'GET /api/settings': { default_model: null },
      'PUT /api/endpoints/choice': undefined,
      'POST /api/endpoints': saved,
      'PATCH /api/endpoints/m': saved,
      'DELETE /api/endpoints/m': undefined,
      'POST /api/auth/logout': undefined,
    });

  it('chooses, edits and deletes a model', async () => {
    const s = routes();
    dialogs({ confirm: true });
    render(Settings);
    await shown('me@example.com');
    const radios = screen.getAllByRole('radio');
    await fireEvent.click(radios[1]);
    await fireEvent.click(radios[0]);
    await press('Edit');
    await press('Save');
    await press('Delete');
    await vi.waitFor(() => expect(s.sent('DELETE /api/endpoints/m')).toHaveLength(1));
    expect(s.sent('PUT /api/endpoints/choice')).toContainEqual({ choice: 'm' });
    expect(s.sent('PATCH /api/endpoints/m')).toHaveLength(1);
  });

  it('adds a model, and signs out', async () => {
    const assign = page('/settings');
    const s = routes();
    render(Settings);
    await press('Add model');
    await press('Cancel');
    await press('Add model');
    await type('Name', 'N');
    await type('URL', 'https://a.example/v1');
    await type('Model', 'x');
    await type('Context size in tokens', '8000');
    await type(/^Key/, 'k');
    await press('Save');
    await press('Sign out');
    await vi.waitFor(() => expect(assign).toHaveBeenCalledWith('/signin'));
    expect(s.sent('POST /api/endpoints')).toHaveLength(1);
  });

  it('says why something failed', async () => {
    const s = routes();
    s.routes['GET /api/endpoints'] = refusal('Down.', 503);
    render(Settings);
    await shown('Down.');
  });
});

describe('admin', () => {
  const GB = 1024 ** 3;
  const row = (id: string, status: string) => ({
    id,
    email: `${id}@example.com`,
    status,
    storage_used: 5,
    storage_limit: GB,
  });
  const routes = (shared: unknown = null) =>
    server({
      'GET /api/auth/me': { id: 'me' },
      'GET /api/settings': { deletion_days: 30, default_model: saved },
      'GET /api/endpoints': { models: [], shared, choice: null },
      'GET /api/admin/accounts': [row('me', 'active'), { ...row('you', 'disabled'), storage_used: 2 * GB }],
      'POST /api/admin/accounts': { email: 'new@example.com', temporary_password: 'temp-pw' },
      'PATCH /api/admin/accounts/you': {},
      'DELETE /api/admin/accounts/you': undefined,
      'PUT /api/endpoints/shared': saved,
    });

  it('adds, enables, limits and deletes people', async () => {
    const s = routes();
    dialogs({ confirm: true, prompt: '3' });
    render(Admin);
    await shown(/2.0 GB of 1.0 GB/);
    await type('Email', 'new@example.com');
    await press('Add person');
    await fireEvent.submit(screen.getByRole('button', { name: 'Add person' }).closest('form') as HTMLFormElement);
    await shown('temp-pw');
    expect(s.sent('POST /api/admin/accounts')).toHaveLength(1);
    await press('Enable');
    await press('Storage limit', 1);
    await press('Delete');
    await vi.waitFor(() => expect(s.sent('DELETE /api/admin/accounts/you')).toHaveLength(1));
    expect(s.sent('PATCH /api/admin/accounts/you')).toEqual([{ enabled: true }, { storage_limit: 3 * GB }]);
  });

  it('sets the shared model', async () => {
    const s = routes();
    render(Admin);
    await press('Set shared model');
    await press('Cancel');
    await press('Set shared model');
    await type(/^Key/, 'k');
    await press('Save');
    await vi.waitFor(() => expect(s.sent('PUT /api/endpoints/shared')).toHaveLength(1));
  });

  it('will not change the shared model for someone who cannot see where it is', async () => {
    const s = routes({ name: 'Shared', model: 's' });
    s.routes['POST /api/admin/accounts'] = refusal('Sign in again.', 403);
    render(Admin);
    await shown('To change it, sign out and sign in again.');
    await type('Email', 'new@example.com');
    await press('Add person');
    await shown('Sign in again.');
  });

  it('offers to change one it can see', async () => {
    routes(saved);
    render(Admin);
    await press('Change shared model');
    await shown('Details');
  });
});
