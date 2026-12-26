SELECT e.at, e.approval_id, a.title, a.requested_by, e.kind, e.who, e.via, e.detail, a.status AS outcome
  FROM blok_approval_events e
  JOIN blok_approvals a ON a.id = e.approval_id
 WHERE (CAST(:approval AS TEXT) IS NULL OR e.approval_id = :approval)
   AND (CAST(:since AS TEXT) IS NULL OR e.at >= :since)
 ORDER BY e.at, e.id
 LIMIT 10000
