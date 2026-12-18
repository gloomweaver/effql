-- name: InsertThing :exec
INSERT INTO things (
  id, small, n, big, f, num, flag, label, uid, born, at, dur, data, raw, ip,
  mood, moods, ints, path, paths, attrs, email, span, cash, pt, home
) VALUES (
  @id, @small, @n, @big, @f, @num, @flag, @label, @uid, @born, @at, @dur, @data, @raw, @ip,
  @mood, @moods, @ints, @path, @paths, @attrs, @email, @span, @cash, @pt, @home
);

-- name: GetThing :one
SELECT * FROM things WHERE id = @id;

-- name: ListHomes :many
SELECT t.id, t.home, o.label AS other_label
FROM things t LEFT JOIN things o ON o.id = t.id + 1000
ORDER BY t.id;
