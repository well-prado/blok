# Laravel on Octane with FrankenPHP: workers stay in memory between requests, as in the other contenders.
FROM dunglas/frankenphp:1-php8.4-bookworm
RUN install-php-extensions pdo_pgsql pcntl opcache zip
COPY --from=composer:2 /usr/bin/composer /usr/bin/composer
WORKDIR /srv/laravel
RUN composer create-project --no-interaction --no-progress --prefer-dist laravel/laravel:^13 . \
 && composer require --no-interaction --no-progress laravel/octane \
 && composer install --no-interaction --no-progress --no-dev --optimize-autoloader \
 && php artisan octane:install --server=frankenphp --no-interaction
COPY app app
COPY routes routes
COPY bootstrap/app.php bootstrap/app.php
ENV APP_ENV=production APP_DEBUG=false LOG_CHANNEL=stderr LOG_LEVEL=error DB_CONNECTION=pgsql CACHE_STORE=array SESSION_DRIVER=array
CMD ["sh", "-c", "php artisan config:cache && php artisan route:cache && exec php artisan octane:frankenphp --host=0.0.0.0 --port=8080"]
