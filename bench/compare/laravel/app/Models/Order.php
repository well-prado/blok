<?php

namespace App\Models;

use Illuminate\Database\Eloquent\Concerns\HasUuids;
use Illuminate\Database\Eloquent\Model;

class Order extends Model
{
    use HasUuids;

    public $timestamps = false;

    protected $fillable = ['customer', 'amount'];

    protected $attributes = ['status' => 'new'];

    protected $visible = ['id', 'customer', 'amount', 'status'];
}
