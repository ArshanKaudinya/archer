import { formatDate } from "../dates";

export interface Shipment {
  trackingNumber: string;
  shippedAt: number;
  address: string[];
}

export function labelLines(shipment: Shipment): string[] {
  return [`Shipped ${formatDate(shipment.shippedAt)}`, ...shipment.address, shipment.trackingNumber];
}
