-- Who used the last authenticator code (the 30 seconds in `totp_last_step`): the browser's device key and the address.
-- The same code entered again from elsewhere is a replay of a code someone saw, and the user is told (auth.rs).
ALTER TABLE users ADD COLUMN totp_last_device BYTEA, ADD COLUMN totp_last_ip TEXT;
