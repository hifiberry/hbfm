ALTER TABLE users ADD COLUMN missing_since TIMESTAMPTZ;
ALTER TABLE users ADD COLUMN deletion_notice_sent_at TIMESTAMPTZ;
