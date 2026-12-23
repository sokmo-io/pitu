<?php
// The answer of the application in https-load, from PHP. Without a framework,
// so the time is that of the server and of PHP-FPM.
$size = 1024 * match ($_SERVER['REQUEST_URI']) {
    '/1k' => 1, '/10k' => 10, '/100k' => 100, '/1024k' => 1024,
};
header('Content-Type: text/html; charset=utf-8');
header('Cache-Control: no-cache, private');
header('Vary: X-Inertia');
header("Content-Length: $size");
setcookie('session', bin2hex(random_bytes(84)), ['path' => '/', 'secure' => true, 'httponly' => true, 'samesite' => 'lax']);
echo str_repeat('abcdefghijklmnopqrstuvwxyz012345', intdiv($size, 32));
