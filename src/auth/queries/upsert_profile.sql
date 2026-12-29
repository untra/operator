INSERT INTO user_profile
VALUES (?1, ?2, ?3)
ON CONFLICT(user_id, profile_id) DO UPDATE
SET instance_operations = excluded.instance_operations
