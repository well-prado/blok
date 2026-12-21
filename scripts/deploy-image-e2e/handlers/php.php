<?php
use Carbon\Carbon;

return function (array $input, array $ctx) {
    $row = $ctx['sql']('SELECT CAST($1 AS TEXT) AS lang, version() AS db', [$input['lang']])['rows'][0];
    // A Composer package from locks/php (ADR 0042).
    $day = Carbon::create(2026, 12, 31)->addDay()->toDateString();
    return ['lang' => $row['lang'], 'db' => $row['db'], 'package' => $day];
};
