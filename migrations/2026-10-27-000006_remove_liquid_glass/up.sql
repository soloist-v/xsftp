UPDATE settings SET value = 'dark'
WHERE key = 'theme_id' AND value = 'liquid-glass';

DELETE FROM themes WHERE id = 'liquid-glass';

DELETE FROM settings
WHERE key IN ('liquid_glass_rev', 'default_theme_liquid_glass');
