DELETE FROM fleet_devices
WHERE id NOT IN (
    SELECT id FROM (
        SELECT id, ROW_NUMBER() OVER (
            PARTITION BY kind, name ORDER BY last_seen DESC, id DESC
        ) AS rn
        FROM fleet_devices
    ) WHERE rn = 1
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_fleet_devices_kind_name ON fleet_devices(kind, name);
