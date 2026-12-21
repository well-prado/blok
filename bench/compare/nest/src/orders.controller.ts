import { Body, Controller, Get, Param, Post } from "@nestjs/common";
import { CreateOrder } from "./orders.dto.js";
import { OrdersService } from "./orders.service.js";

@Controller("orders")
export class OrdersController {
  constructor(private readonly orders: OrdersService) {}

  @Get(":id")
  get(@Param("id") id: string) {
    return this.orders.get(id);
  }

  @Post()
  create(@Body() order: CreateOrder) {
    return this.orders.create(order);
  }
}
