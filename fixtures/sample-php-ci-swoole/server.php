<?php
$server = new Swoole\Http\Server('0.0.0.0', 9501);
$server->on('request', function ($req, $res) {
    global $requestCounter;
    $requestCounter++;
    sleep(1);
    $res->header('Content-Type', 'application/json');
    $res->end(json_encode(['status' => 'ok']));
});
$server->start();
