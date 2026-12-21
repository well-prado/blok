<?php
use Carbon\Carbon;

return function (array $input, array $ctx) {
    $row = $ctx['sql']('SELECT CAST($1 AS TEXT) AS lang, version() AS db', [$input['lang']])['rows'][0];
    // A Composer package from locks/php/composer.lock (ADR 0042), installed in the image's build stage.
    $day = Carbon::create(2026, 12, 31)->addDay()->toDateString();
    return ['lang' => $row['lang'], 'db' => $row['db'] . " ($day)"];
};
