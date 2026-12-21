-- @blok/privacy: the subject's current decision for each purpose (workflows/privacy/consents@1),
-- the latest row of each purpose's insert-only history (BLOK-166).
SELECT c.purpose, c.terms_version AS "termsVersion", c.granted, c.at
  FROM blok_privacy_consents c
 WHERE c.subject = :subject
   AND NOT EXISTS (
         SELECT 1 FROM blok_privacy_consents n
          WHERE n.subject = c.subject AND n.purpose = c.purpose
            AND (n.at > c.at OR (n.at = c.at AND n.id > c.id)))
 ORDER BY c.purpose
