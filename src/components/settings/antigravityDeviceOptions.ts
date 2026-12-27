import type { TFunction } from "i18next";
import type { RemoteDevice } from "@/lib/api/remote";

export type PairedDevice = Pick<RemoteDevice, "id" | "name" | "firstPairedAt">;
export type DeviceOption = { id: string; label: string; ambiguous: boolean; selectable: boolean };

// 两个实测入口共用同一份显示结果。设备身份只用于提交，不能当作空名称兜底。
export function antigravityDeviceOptions(
  devices: PairedDevice[],
  t: TFunction,
  language: string,
  invalidDeviceId?: string | null
): DeviceOption[] {
  const names = devices.map(({ name }) => name.trim().replace(/\s+/g, " "));
  const duplicated = (values: string[]) => {
    const seen = new Set<string>();
    const repeated = new Set<string>();
    for (const value of values) {
      if (seen.has(value)) repeated.add(value);
      seen.add(value);
    }
    return repeated;
  };
  // 占位和主机范围都是列表中的真实选项。加上配对时间后仍需再次排除碰撞。
  const reserved = [
    t("antigravityRemote.takeover.selectDevice"),
    t("antigravityRemote.takeover.devAllDevices"),
  ];
  const sameNames = duplicated([...names, ...reserved]);
  const labels = devices.map(({ firstPairedAt }, i) => {
    const name = names[i];
    if (name && !sameNames.has(name)) return name;
    const title = name || t("antigravityRemote.approval.unnamed");
    const date = new Date(firstPairedAt);
    return firstPairedAt > 0 && Number.isFinite(date.getTime())
      ? t("antigravityRemote.approval.paired", { name: title, time: date.toLocaleString(language) })
      : title;
  });
  const collisions = duplicated([...labels, ...reserved]);
  return devices.map(({ id }, i) => ({
    id,
    label: labels[i],
    ambiguous: collisions.has(labels[i]),
    selectable: id !== invalidDeviceId && !collisions.has(labels[i]),
  }));
}
