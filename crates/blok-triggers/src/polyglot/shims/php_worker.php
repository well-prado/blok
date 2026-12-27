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

// What a handler says (ADR 0072): $ctx['log'], $ctx['metrics'] and what it prints leave as frames no
// reply answers, with the id of the request that said it, so the host knows the run of each line.
final class BlokSaying
{
    public ?int $request = null;
    private string $printed = '';

    public function __construct(private $proto)
    {
    }

    public function log(string $level, mixed $message, ?array $fields = null, bool $printed = false): void
    {
        $text = is_string($message) || $message instanceof \Stringable ? (string) $message : (string) json_encode($message);
        $line = ['call' => 'log', 'level' => $level, 'message' => substr($text, 0, 65536), 'fields' => (object) ($fields ?? [])];
        $this->tell($printed ? $line + ['printed' => true] : $line);
    }

    public function metric(string $kind, string $name, mixed $value, ?array $labels): void
    {
        $value = (is_int($value) || is_float($value)) && is_finite($value) ? $value : null;
        $this->tell(['call' => 'metric', 'kind' => $kind, 'name' => $name, 'value' => $value, 'labels' => (object) ($labels ?? [])]);
    }

    /** What echo and print wrote: whole lines leave at once, the rest waits for its end. */
    public function print(string $text): void
    {
        if ($this->request === null) {
            fwrite(STDERR, $text);
            return;
        }
        $this->printed .= $text;
        if (str_ends_with($this->printed, "\n") || strlen($this->printed) > 65536) {
            $this->finish();
        }
    }

    public function finish(): void
    {
        $text = str_ends_with($this->printed, "\n") ? substr($this->printed, 0, -1) : $this->printed;
        $this->printed = '';
        if ($text !== '') {
            $this->log('info', $text, null, true);
        }
    }

    private function tell(array $line): void
    {
        if ($this->request !== null) {
            $line['id'] = $this->request;
        }
        $flags = JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE | JSON_INVALID_UTF8_SUBSTITUTE | JSON_PARTIAL_OUTPUT_ON_ERROR;
        fwrite($this->proto, "\x1e" . json_encode($line, $flags) . "\n");
        fflush($this->proto);
    }
}

/** `$ctx['log']->info('charged', ['cents' => 990])` */
final class BlokLog
{
    public function __construct(private BlokSaying $saying)
    {
    }

    public function debug(mixed $message, ?array $fields = null): void
    {
        $this->saying->log('debug', $message, $fields);
    }

    public function info(mixed $message, ?array $fields = null): void
    {
        $this->saying->log('info', $message, $fields);
    }

    public function warn(mixed $message, ?array $fields = null): void
    {
        $this->saying->log('warn', $message, $fields);
    }

    public function error(mixed $message, ?array $fields = null): void
    {
        $this->saying->log('error', $message, $fields);
    }
}

/** `$ctx['metrics']->count('orders_paid', 1, ['plan' => 'pro'])`; a time is in milliseconds. */
final class BlokMetrics
{
    public function __construct(private BlokSaying $saying)
    {
    }

    public function count(string $name, mixed $value = 1, ?array $labels = null): void
    {
        $this->saying->metric('count', $name, $value, $labels);
    }

    public function gauge(string $name, mixed $value, ?array $labels = null): void
    {
        $this->saying->metric('gauge', $name, $value, $labels);
    }

    public function time(string $name, mixed $value, ?array $labels = null): void
    {
        $this->saying->metric('time', $name, $value, $labels);
    }
}

$blokSaying = new BlokSaying($blokProto);
$blokSaid = ['log' => new BlokLog($blokSaying), 'metrics' => new BlokMetrics($blokSaying)];
ob_start(static function (string $buffer) use ($blokSaying): string {
    $blokSaying->print($buffer);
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

/** A call to the host: its frame out, one reply line in, while this request holds the worker. */
function blok_ask($proto, array $call, string $failed): array
{
    // Encoded here, not by blok_frame: its fallback failure frame would read as this request's answer.
    $flags = JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE | JSON_PRESERVE_ZERO_FRACTION | JSON_THROW_ON_ERROR;
    fwrite($proto, "\x1e" . json_encode($call, $flags) . "\n");
    fflush($proto);
    $line = fgets(STDIN);
    if ($line === false) {
        throw new BlokError($failed, "the Blok host closed the worker during \$ctx['{$call['call']}']");
    }
    $reply = json_decode($line, true, 512, JSON_THROW_ON_ERROR);
    if (empty($reply['ok'])) {
        throw new BlokError((string) ($reply['code'] ?? $failed), (string) ($reply['message'] ?? ''));
    }
    return $reply;
}

/**
 * $ctx['kv'] (ADR 0050): the host's key-value store, for effects ["kv"] (["kv.read"]: get only).
 * `$ctx['kv']->set('seen', ['n' => 1], ttlMs: 60000)`, `$ctx['kv']->incr('hits')` -> 1
 */
final class BlokKv
{
    public function __construct(private $proto)
    {
    }

    public function get(string $key, bool $fresh = false): mixed
    {
        return $this->op(['op' => 'get', 'key' => $key, 'fresh' => $fresh]);
    }

    public function set(string $key, mixed $value, ?int $ttlMs = null): void
    {
        $this->op(['op' => 'set', 'key' => $key, 'value' => $value, 'ttlMs' => $ttlMs]);
    }

    public function delete(string $key): void
    {
        $this->op(['op' => 'del', 'key' => $key]);
    }

    public function del(string $key): void
    {
        $this->delete($key);
    }

    public function incr(string $key, int $by = 1, ?int $ttlMs = null): int
    {
        return $this->op(['op' => 'incr', 'key' => $key, 'by' => $by, 'ttlMs' => $ttlMs]);
    }

    public function publish(string $channel, mixed $payload = null): int
    {
        return $this->op(['op' => 'publish', 'channel' => $channel, 'payload' => $payload]);
    }

    private function op(array $fields): mixed
    {
        try {
            return blok_ask($this->proto, ['call' => 'kv'] + $fields, 'kv_unavailable')['value'] ?? null;
        } catch (\JsonException $e) {
            throw new BlokError('kv_invalid', 'the value is not JSON-encodable: ' . $e->getMessage(), $e);
        }
    }
}

// $ctx['sql'] (ADR 0020): a call frame out, one reply line in, while this request holds the worker.
// $ctx['sql']($text, $params) -> ['rows' => ..., 'rowsAffected' => ...]; a list of ['sql' => ..., 'params' => [...]] is one transaction.
$blokSql = static function ($query, ?array $params = []) use ($blokProto) {
    $batch = is_array($query);
    $statements = $batch ? $query : [['sql' => $query, 'params' => $params ?? []]];
    $reply = blok_ask($blokProto, ['call' => 'sql', 'statements' => $statements], 'sql_error');
    return $batch ? $reply['results'] : $reply['results'][0];
};

// $ctx['stopped']() (BLOK-463): whether the run was asked to stop, or nobody waits for the answer.
$blokStopped = static function () use ($blokProto): bool {
    blok_frame($blokProto, ['call' => 'stopped']);
    $line = fgets(STDIN);
    $reply = $line === false ? [] : (json_decode($line, true) ?? []);
    return empty($reply['ok']) || ($reply['value'] ?? true) === true;
};

// A fatal error ends the process without an exception. One of the code itself (a function or class two
// files declare, since every PHP node shares the worker) comes back at each try: the request gets it
// as its answer instead of `worker_lost`, which a durable run tries again (BLOK-658).
$blokLoading = false;
register_shutdown_function(static function () use ($blokProto, $blokSaying, &$blokLoading): void {
    $error = error_get_last();
    $fatal = $blokLoading ? E_ERROR | E_PARSE | E_CORE_ERROR | E_COMPILE_ERROR : E_COMPILE_ERROR;
    if ($blokSaying->request === null || $error === null || ($error['type'] & $fatal) === 0) {
        return;
    }
    $message = strtok($error['message'], "\n") . " in {$error['file']}:{$error['line']}";
    if (preg_match('/^Cannot (re)?declare/', $message)) {
        $message .= '. Every PHP node of the project shares one worker: give each its own namespace.';
    }
    blok_frame($blokProto, ['ok' => false, 'code' => 'invalid_handler', 'message' => $message]);
});

$blokKv = new BlokKv($blokProto);
$blokHandlers = [];
while (($line = fgets(STDIN)) !== false) {
    $line = trim($line);
    if ($line === '') {
        continue;
    }
    try {
        $req = json_decode($line, true, 512, JSON_THROW_ON_ERROR);
        $blokSaying->request = is_int($req['id'] ?? null) ? $req['id'] : null;
        $blokLoading = true;
        $handler = blok_load($blokHandlers, (string) ($req['module'] ?? ''));
        $blokLoading = false;
        $out = $handler($req['input'] ?? [], ['sql' => $blokSql, 'kv' => $blokKv, 'stopped' => $blokStopped] + $blokSaid + ($req['ctx'] ?? []));
        if ($out === null || $out === []) {
            $out = new stdClass();
        }
        $payload = ['ok' => true, 'output' => $out];
    } catch (\Throwable $e) {
        $blokLoading = false;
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
    $blokSaying->finish();
    blok_frame($blokProto, $payload);
    $blokSaying->request = null;
}
