SELECT a.id, a.title, a.details, a.kind, a.form_json, a.requested_by, a.created_at, a.expires_at_ms
  FROM blok_approvals a
  JOIN blok_approval_approvers p ON p.approval_id = a.id AND p.round = a.round
 WHERE p.approver_id = :person AND a.status = 'open' AND a.expires_at_ms > :now
 ORDER BY a.expires_at_ms, a.id
 LIMIT 200
