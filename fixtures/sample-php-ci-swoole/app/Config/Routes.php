<?php
// CodeIgniter 4 + Swoole fixture (TZ Section 2.3 P0)
$routes->get('api/v1/orders', 'OrdersController::index');
$routes->post('api/v1/orders', 'OrdersController::create');
$req = service('request');
$orders = model('OrderModel');
