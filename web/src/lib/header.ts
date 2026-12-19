import { api, type Account } from './api';

// Signed-out visitors are sent to sign in; admins also get the accounts link.
api<Account>('GET', '/api/auth/me')
  .then((me) => {
    if (me.is_admin) document.getElementById('admin-link')!.hidden = false;
  })
  .catch(() => {});
