import { IsInt, IsNotEmpty, IsString, Min } from "class-validator";

export class CreateOrder {
  @IsString()
  @IsNotEmpty()
  customer!: string;

  @IsInt()
  @Min(1)
  amount!: number;
}
