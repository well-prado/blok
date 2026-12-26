// Blok persistent PHP worker: NDJSON requests on stdin, "\x1e"-framed responses on fd 1.
// Handlers are files that `return function (array $input, array $ctx) { ... };`.
// Business errors: `throw new BlokError('declared_code', 'message');`. A retryable one can say how long
// the service asked to wait (a 429's Retry-After): `new BlokError('rate_limited', 'busy', retryAfterMs: 7000)`.
// `details: ['status' => 403]`, up to 64 KiB, is what the workflow reads as ${error.details}; never a secret.
class BlokError extends RuntimeException
{
    public $code;
    public $retryAfterMs;
    public $details;

    public function __construct(string $code, string $message = '', ?\Throwable $previous = null, int|float|null $retryAfterMs = null, ?array $details = null)
    {
        parent::__construct($message, 0, $previous);
        $this->code = $code;
        $this->retryAfterMs = $retryAfterMs;
        $this->details = $details;
    }
}

$blokProto = fopen('php://fd/1', 'w');
ob_start(static function (string $buffer): string {
    fwrite(STDERR, $buffer);
    return '';
}, 1);

// The Composer packages the handlers declare (ADR 0042), installed from locks/php/composer.lock.
if (isset($argv[1]) && $argv[1] !== '') {
    require_once $argv[1];
}

function blok_frame($proto, array $payload): void
{
    $flags = JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE | JSON_INVALID_UTF8_SUBSTITUTE | JSON_PRESERVE_ZERO_FRACTION;
    $json = json_encode($payload, $flags);
    if ($json === false) {
        $json = json_encode([
            'ok' => false,
            'code' => 'node_runtime_error',
            'message' => 'Handler output is not JSON-encodable: ' . json_last_error_msg(),
        ]);
    }
    fwrite($proto, "\x1e" . $json . "\n");
    fflush($proto);
}

function blok_load(array &$cache, string $path): callable
{
    if (!isset($cache[$path])) {
        if ($path === '' || !is_file($path)) {
            throw new BlokError('invalid_handler', "PHP handler file not found: $path");
        }
        $handler = (static function (string $blokHandlerPath) {
            return require $blokHandlerPath;
        })($path);
        if (!is_callable($handler)) {
            throw new BlokError('invalid_handler', "$path must return a callable: return function (array \$input, array \$ctx) { ... };");
        }
        $cache[$path] = $handler;
    }
    return $cache[$path];
}

// $ctx['sql'] (ADR 0020): a call frame out, one reply line in, while this request holds the worker.
// $ctx['sql']($text, $params) -> ['rows' => ..., 'rowsAffected' => ...]; a list of ['sql' => ..., 'params' => [...]] is one transaction.
$blokSql = static function ($query, ?array $params = []) use ($blokProto) {
    $batch = is_array($query);
    // Encoded here, not by blok_frame: its fallback failure frame would read as this request's answer.
    $call = ['call' => 'sql', 'statements' => $batch ? $query : [['sql' => $query, 'params' => $params ?? []]]];
    fwrite($blokProto, "\x1e" . json_encode($call, JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE | JSON_THROW_ON_ERROR) . "\n");
    fflush($blokProto);
    $line = fgets(STDIN);
    if ($line === false) {
        throw new BlokError('sql_error', "the Blok host closed the worker during \$ctx['sql']");
    }
    $reply = json_decode($line, true, 512, JSON_THROW_ON_ERROR);
    if (empty($reply['ok'])) {
        throw new BlokError((string) ($reply['code'] ?? 'sql_error'), (string) ($reply['message'] ?? ''));
    }
    return $batch ? $reply['results'] : $reply['results'][0];
};

$blokHandlers = [];
while (($line = fgets(STDIN)) !== false) {
    $line = trim($line);
    if ($line === '') {
        continue;
    }
    try {
        $req = json_decode($line, true, 512, JSON_THROW_ON_ERROR);
        $handler = blok_load($blokHandlers, (string) ($req['module'] ?? ''));
        $out = $handler($req['input'] ?? [], ['sql' => $blokSql] + ($req['ctx'] ?? []));
        if ($out === null || $out === []) {
            $out = new stdClass();
        }
        $payload = ['ok' => true, 'output' => $out];
    } catch (\Throwable $e) {
        $props = get_object_vars($e);
        $code = isset($props['code']) && is_string($props['code']) && $props['code'] !== ''
            ? $props['code']
            : 'node_runtime_error';
        $payload = ['ok' => false, 'code' => $code, 'message' => $e->getMessage()];
        $wait = $props['retryAfterMs'] ?? null;
        if ((is_int($wait) || is_float($wait)) && is_finite($wait) && $wait > 0) {
            $payload['retryAfterMs'] = $wait;
        }
        $details = $props['details'] ?? null;
        if (is_array($details) && !array_is_list($details) && json_encode($details) !== false) {
            $payload['details'] = $details;
        }
    }
    blok_frame($blokProto, $payload);
}
