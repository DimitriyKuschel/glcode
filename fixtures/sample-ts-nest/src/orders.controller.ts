@Controller('v1/orders')
export class OrdersController {
  @Get()
  listOrders() {
    return [];
  }

  @Post('checkout')
  checkout() {
    return { ok: true };
  }
}
