export interface Shipment {
  trackingNumber: string;
  shippedAt: number;
  address: string[];
}

function formatDate(ms: number): string {
  const date = new Date(ms);
  const month = String(date.getUTCMonth() + 1).padStart(2, "0");
  const day = String(date.getUTCDate()).padStart(2, "0");
  return `${date.getUTCFullYear()}-${month}-${day}`;
}

export function labelLines(shipment: Shipment): string[] {
  return [`Shipped ${formatDate(shipment.shippedAt)}`, ...shipment.address, shipment.trackingNumber];
}
