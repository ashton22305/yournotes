import { api, type Account } from './api';

// Signed-out visitors are sent to sign in; admins also get the accounts link.
api<Account>('GET', '/api/auth/me')
  .then((me) => {
    const link = document.getElementById('admin-link');
    if (me.is_admin && link) link.hidden = false;
  })
  .catch(() => {});
