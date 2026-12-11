-- Room trust-code failures counted inside the database, under one row lock: concurrent wrong codes cannot all read the
-- same trust_fails and each write the same +1 (the race in join-room before this). Returns locked_now = true when this
-- failure locked the room (trust_locked_until is set and trust_fails goes back to 0), else fails_now is the new count.
-- Only the Edge Functions (service role) may call it. Same pattern as 0012 (redeem_setup_code_guarded).
-- Run once in the Supabase SQL Editor of the project's owner, AFTER 0012 (not run yet). Nothing here connects to the database.

create or replace function public.record_trust_failure(p_room_code text, p_fail_limit int, p_lock_seconds int)
returns table (locked_now boolean, fails_now int)
language plpgsql
security definer
set search_path = public
as $$
declare
  current_fails int;
  next_fails int;
  is_locked boolean;
begin
  select r.trust_fails into current_fails from public.rooms r where r.code = p_room_code for update;
  if not found then
    return query select false, 0;
    return;
  end if;
  next_fails := coalesce(current_fails, 0) + 1;
  is_locked := next_fails >= p_fail_limit;
  update public.rooms
     set trust_fails = case when is_locked then 0 else next_fails end,
         trust_locked_until = case when is_locked then now() + make_interval(secs => p_lock_seconds) else null end
   where code = p_room_code;
  return query select is_locked, case when is_locked then 0 else next_fails end;
end;
$$;

revoke all on function public.record_trust_failure(text, int, int) from public, anon, authenticated;
grant execute on function public.record_trust_failure(text, int, int) to service_role;
