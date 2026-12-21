<?php

namespace App\Http\Controllers;

use App\Models\Order;
use Illuminate\Http\JsonResponse;
use Illuminate\Http\Request;

class OrderController extends Controller
{
    public function show(string $id): Order
    {
        return Order::findOrFail($id);
    }

    public function store(Request $request): JsonResponse
    {
        $order = Order::create($request->validate([
            'customer' => ['required', 'string'],
            'amount' => ['required', 'integer', 'min:1'],
        ]));

        return response()->json($order, 201);
    }
}
