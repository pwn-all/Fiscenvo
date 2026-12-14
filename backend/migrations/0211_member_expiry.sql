-- Members for a time, and auditors (B161; FTA Requirements Document 3.1: auditors retrieve the records, 3.2.1 and 3.2.3:
-- documentation and audit trails for internal and government auditors; docs/SECURITY-MODEL.md "Auditors").
-- `valid_until`: the membership ends then, set on the invitation (none: until revoked); `auditor`: an accountant who
-- reads every area their role reaches and the audit log, and changes nothing. Existing members keep what they had.
ALTER TABLE memberships ADD COLUMN valid_until TIMESTAMPTZ, ADD COLUMN auditor BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE invitations ADD COLUMN valid_until TIMESTAMPTZ, ADD COLUMN auditor BOOLEAN NOT NULL DEFAULT false;
CREATE INDEX memberships_valid_until_idx ON memberships (valid_until) WHERE valid_until IS NOT NULL;
