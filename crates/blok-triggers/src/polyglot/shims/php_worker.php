// Blok persistent PHP worker: NDJSON requests on stdin, "\x1e"-framed responses on fd 1.
// Handlers are files that `return function (array $input, array $ctx) { ... };`.
// Business errors: `throw new BlokError('declared_code', 'message');`.
class BlokError extends RuntimeException
{
    public $code;

    public function __construct(string $code, string $message = '', ?\Throwable $previous = null)
    {
        parent::__construct($message, 0, $previous);
        $this->code = $code;
    }
}

$blokProto = fopen('php://fd/1', 'w');
ob_start(static function (string $buffer): string {
    fwrite(STDERR, $buffer);
    return '';
}, 1);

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

$blokHandlers = [];
while (($line = fgets(STDIN)) !== false) {
    $line = trim($line);
    if ($line === '') {
        continue;
    }
    try {
        $req = json_decode($line, true, 512, JSON_THROW_ON_ERROR);
        $handler = blok_load($blokHandlers, (string) ($req['module'] ?? ''));
        $out = $handler($req['input'] ?? [], $req['ctx'] ?? []);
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
    }
    blok_frame($blokProto, $payload);
}
