import { Injectable, NotFoundException, type OnModuleDestroy } from "@nestjs/common";
import { randomUUID } from "node:crypto";
import pg from "pg";
import type { CreateOrder } from "./orders.dto.js";

pg.types.setTypeParser(pg.types.builtins.INT8, Number);

@Injectable()
export class OrdersService implements OnModuleDestroy {
  private readonly pool = new pg.Pool({ connectionString: process.env.DATABASE_URL, max: 10 });

  async get(id: string) {
    const { rows } = await this.pool.query("SELECT id, customer, amount, status FROM orders WHERE id = $1", [id]);
    if (!rows[0]) throw new NotFoundException("No such order.");
    return rows[0];
  }

  async create(order: CreateOrder) {
    const { rows } = await this.pool.query(
      "INSERT INTO orders (id, customer, amount) VALUES ($1, $2, $3) RETURNING id, customer, amount, status",
      [randomUUID(), order.customer, order.amount],
    );
    return rows[0];
  }

  onModuleDestroy() {
    return this.pool.end();
  }
}
