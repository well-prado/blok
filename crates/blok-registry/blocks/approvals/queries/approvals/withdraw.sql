-- The run that asked failed or was stopped: nobody is asked any more.
UPDATE blok_approvals SET status = 'withdrawn' WHERE id = :id AND status = 'open'
