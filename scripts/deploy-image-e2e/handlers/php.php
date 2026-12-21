<?php
return function (array $input, array $ctx) {
    $row = $ctx['sql']('SELECT CAST($1 AS TEXT) AS lang, version() AS db', [$input['lang']])['rows'][0];
    return ['lang' => $row['lang'], 'db' => $row['db']];
};
