-- Company SMTP server (host, port, TLS mode, credentials, sender), sealed with the company key.
ALTER TABLE companies ADD COLUMN smtp_enc BYTEA;
