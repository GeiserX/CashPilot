INSERT OR IGNORE INTO removed_services(slug, removed_at)
SELECT e.slug, e.created_at FROM runtime_events e
WHERE e.event = 'removed'
  AND e.id = (SELECT MAX(id) FROM runtime_events
              WHERE slug = e.slug AND event IN ('removed', 'deployed', 'restored', 'proxied_deployed'))
  AND NOT EXISTS (SELECT 1 FROM deployments d WHERE d.slug = e.slug);
