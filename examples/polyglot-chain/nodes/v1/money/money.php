<?php
return function (array $input, array $ctx): array {
    $text = fn (int $cents): string => 'R$ ' . number_format($cents / 100, 2, ',', '.');
    return ['texts' => array_map($text, $input['amounts'])];
};
