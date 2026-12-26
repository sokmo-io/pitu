# Laravel behind Pitu

Laravel sees every request come from `127.0.0.1`, because Pitu asks it from there. Tell Laravel to trust that address, and it knows the visitor, the scheme and the host.

This page is for a site with a `port`. A site [with PHP-FPM](php.md) needs none of it, because PHP gets the visitor directly.

## Trust Pitu

In `bootstrap/app.php`:

```php
->withMiddleware(function (Middleware $middleware): void {
    $middleware->trustProxies(at: ['127.0.0.1']);
})
```

That is all. It stays the same if Cloudflare or another proxy stands in front of Pitu. Then you tell [Pitu whom to believe](proxies.md), and Laravel still trusts only Pitu.

Do not write `at: '*'`. It works, but it trusts whoever reaches the application, also when its port is open by mistake.

| In Laravel | What it gives |
| --- | --- |
| `$request->ip()` | The address of the visitor |
| `$request->isSecure()` | Whether the visitor used HTTPS |
| `$request->getHost()` | The name that the visitor asked for |
| `url('/')`, `route(…)` | Links with the scheme and the port that the visitor used |

Without this, `$request->ip()` is `127.0.0.1` for everybody. All visitors then share one limit for signing in, and links begin with `http://`.

## Check it

Add a route to `routes/web.php` for a moment, and remove it after that:

```php
use Illuminate\Http\Request;

Route::get('/who', fn (Request $request) => [
    'ip' => $request->ip(),
    'secure' => $request->isSecure(),
    'url' => url('/'),
]);
```

```sh
curl --header 'X-Forwarded-For: 1.1.1.1' https://example.com/who
```

`ip` must be your own address, and never `1.1.1.1`.

## Next

- [Behind Cloudflare or another proxy](proxies.md)
- [What the application gets](sites.md#what-the-application-gets) has every header.
