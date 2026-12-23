-- block it. "Allow YouTube": SafeSearch puts YouTube in Restricted Mode, which
-- hides live streams and live chat (the owner's own included).
--
-- * Command `set_allow_youtube` {allow}: a partner leaves YouTube out of
--   SafeSearch on that PC, or restricts it again. Signed on the phone like
--   the rest, and sensitive: it loosens protection, so it needs a fresh check.

alter table public.commands drop constraint if exists commands_kind_check;
alter table public.commands add constraint commands_kind_check check (kind in (
  'pause', 'resume', 'approve_unblock', 'deny_unblock',
  'set_strictness', 'add_allow', 'uninstall_token', 'reset_password',
  'set_wrong_policy', 'set_allow_youtube'));

create or replace function private.command_is_sensitive(p_kind text) returns boolean
language sql immutable set search_path = '' as $$
  select p_kind in ('pause', 'set_strictness', 'add_allow', 'uninstall_token',
                    'reset_password', 'approve_unblock', 'set_allow_youtube')
$$;
revoke all on function private.command_is_sensitive(text) from public;
