-- name: InsertOwner :exec
INSERT INTO owners (id, email, age) VALUES (@id, @email, @age);

-- name: DeleteOwner :exec
DELETE FROM owners WHERE id = @id;

-- name: InsertPet :exec
INSERT INTO pets (id, owner_id) VALUES (@id, @owner_id);

-- name: FindOwners :many
SELECT id, email FROM owners
WHERE id IN (@ids[]) AND (email = @email? OR @email? IS NULL)
ORDER BY id;

-- name: OwnersOlderThan :nonEmpty
SELECT id FROM owners WHERE age > @age ORDER BY id;

-- name: Birthday :execrows
UPDATE owners SET age = age + 1 WHERE id NOT IN (@skip[]);

-- name: SetPrefs :exec
UPDATE owners SET prefs = @prefs WHERE id = @id;

-- name: GetPrefs :one
SELECT prefs FROM owners WHERE id = @id;
