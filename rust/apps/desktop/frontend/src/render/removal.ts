// The two questions asked before a service is removed, extracted from main.ts so they
// can be TESTED.
//
// Removing a service used to ask one question — "this deletes the managed container and
// its Docker volumes" — and then delete every named volume the container had. For
// Mysterium that volume is the node's keystore; for Storj it is an identity whose ID is
// proof-of-work bound, takes hours to regenerate, and whose loss forfeits the held
// payout balance. Neither is in a backup anywhere. So the user was one confirm away
// from destroying something no one could get back, and the confirm did not say so.
//
// Now removing the service removes the container and keeps the data. Deleting the data
// is a second question, and it names what is lost, volume by volume, in the words the
// catalog uses.
//
// Pure: takes the plan the backend read off the live container, returns text.

import type { DataMount, Deployment, RemovalPlan } from "../wails";
import { t } from "./i18n.js"; // .js so the emitted ESM resolves in Node

// mounts is the defensive read of a Go slice, which marshals to null when empty.
function mounts(list: DataMount[] | null | undefined): DataMount[] {
  return list ?? [];
}

/** Named volumes this service keeps, which deleting the data would destroy. */
export function deletableVolumes(plan: RemovalPlan): DataMount[] {
  return mounts(plan.volumes);
}

/**
 * Every volume still on this computer after the removal, for the answer given. The
 * backend reads it off every container the removal takes, by the rule the removal
 * deletes with, so the text never has to guess what is left.
 */
export function volumesLeft(plan: RemovalPlan, deleteData: boolean): string[] {
  return (deleteData ? plan.leftWhenDeleted : plan.leftWhenKept) ?? [];
}

/** What deleting the data takes: the volumes keeping it leaves and deleting it does not. */
export function deletedWithData(plan: RemovalPlan): string[] {
  const left = volumesLeft(plan, true);
  return volumesLeft(plan, false).filter((name) => !left.includes(name));
}

/**
 * What deleting the data may take or may leave: volumes with the name of an unnamed
 * one, which Docker deletes with their container unless another container still uses
 * them or one was mounted again by name. Never named as deleted.
 */
export function maybeDeletedWithData(plan: RemovalPlan): DataMount[] {
  return deletableVolumes(plan).filter((volume) => volume.uncertain);
}

/** Every volume the plan knows of, once: what the check after the removal looks for. */
export function volumesToCheck(plan: RemovalPlan): string[] {
  return [...new Set([...volumesLeft(plan, false), ...volumesLeft(plan, true)])];
}

/**
 * A text that gives commands, in the runtime's own command line. cli is docker or
 * podman, or "" when nothing could tell which: then the commands say docker, and
 * one more sentence says that Podman takes podman.
 */
function withCommands(key: string, values: Record<string, string>, cli: string): string {
  const text = t(key, {...values, cli: cli || "docker"});
  // On its own line: the text can end in a command, and a copy takes the whole line.
  return cli ? text : `${text}\n${t("main.service.cliMaybePodman")}`;
}

/** Whether deleting the data would destroy something that cannot be recovered. */
export function planHasCritical(plan: RemovalPlan): boolean {
  return deletableVolumes(plan).some((volume) => volume.critical);
}

/**
 * The first question: remove the service at all.
 *
 * It states what survives, because that is the fact that changed and the one a user
 * deciding between "remove" and "stop" needs. Host folders are listed by name: a user
 * who pointed Storj at a 12 TB disk should be able to see that CashPilot is not about
 * to go near it.
 */
export function removeConfirmText(serviceName: string, plan: RemovalPlan, cli: string): string {
  const lines = [t("removal.remove.title", { service: serviceName }), ""];
  // The removal keeps any saved login whatever is answered (services.Manager.remove;
  // other settings, such as an image override, go). The sentence says "any", so it
  // is true with none saved.
  const login = ["", t("removal.loginStays")];
  if (plan.routed) {
    // No container of its own, and its volumes stay whatever is answered: nothing to
    // ask about, and a redeploy is no way to delete them.
    lines.push(withCommands("removal.remove.routed", {}, cli), ...login);
    return lines.join("\n");
  }
  const kept = volumesLeft(plan, false);
  const binds = mounts(plan.binds);
  if (kept.length === 0 && binds.length === 0) {
    // Only what the plan read: no volume stays. Never "nothing else is stored": a
    // saved login stays, and the earnings read for it stay in the history.
    lines.push(t("removal.remove.nothingElse"), ...login);
    return lines.join("\n");
  }
  lines.push(t("removal.remove.dataStays"));
  // Promised only when the second question is really asked.
  if (deleteDataConfirmText(serviceName, plan) !== null) lines.push("", t("removal.remove.askedNext"));
  if (binds.length > 0) {
    lines.push("", t("removal.remove.folders"));
    for (const bind of binds) lines.push(`  ${bind.source}`);
  }
  lines.push(...login);
  return lines.join("\n");
}

/**
 * The second question: also delete the saved data.
 *
 * Returns null when deleting the data would delete nothing the removal leaves
 * otherwise, so the app never asks a question whose answer changes nothing. Cancel keeps the data, which is said out loud: a dialog
 * where the safe choice is the unlabelled one is a trap.
 */
export function deleteDataConfirmText(serviceName: string, plan: RemovalPlan): string | null {
  const deleted = deletedWithData(plan);
  const maybe = maybeDeletedWithData(plan).filter((volume) => !deleted.includes(volume.source));
  if (deleted.length === 0 && maybe.length === 0) return null;
  const volumes = deletableVolumes(plan).filter((volume) => deleted.includes(volume.source));

  const lines = [t("removal.data.title", { service: serviceName }), ""];
  if (planHasCritical(plan)) {
    lines.push(t("removal.data.critical"));
  } else if (deleted.length > 0) {
    // Only when something surely goes: a volume that may stay may keep the service's state.
    lines.push(t("removal.data.fromScratch"));
  }
  if (deleted.length > 0) {
    lines.push("", t("removal.data.list"));
    for (const volume of volumes) {
      lines.push(`  ${volume.source} (${volume.target})`);
      if (volume.holds) lines.push(`    ${volume.holds}`);
    }
    // The rest it takes: copies' own volumes, and what a deploy set aside.
    for (const name of deleted) if (!volumes.some((volume) => volume.source === name)) lines.push(`  ${name}`);
  }
  if (maybe.length > 0) {
    lines.push("", t("removal.data.maybe"));
    for (const volume of maybe) {
      lines.push(`  ${volume.source} (${volume.target})`);
      if (volume.holds) lines.push(`    ${volume.holds}`);
    }
  }
  lines.push("", t("removal.data.cancel"));
  return lines.join("\n");
}

/**
 * The line shown once the service is removed. plan is null when it could not be read,
 * and then the volume names are unknown, which the line says instead of giving a
 * command with nothing to delete in it. present is what a check after the removal
 * found still on this computer of the plan's volumes (volumesToCheck), null when it
 * could not be read. The line says only what that check found: without it, it says
 * the app could not check and how to look, never that anything was deleted. With
 * nothing left, it says only that the data the question listed was deleted: the
 * check looked for no other volume. cli is the command line of the runtime in use,
 * docker or podman, or "" when nothing could tell (withCommands).
 */
export function removedText(slug: string, plan: RemovalPlan | null, deleteData: boolean, present: string[] | null, cli: string, engine = ""): string {
  const text = plan ? removedVolumesText(slug, plan, deleteData, present, cli, engine) : withEngine(withCommands("main.service.removedDataUnknown", {slug}, cli), engine);
  // The removal keeps any saved login whatever was answered (services.Manager.remove).
  // On its own line: the volume text can end in a command.
  return `${text}\n${t("removal.loginStays")}`;
}

/** Identifies the container engine on its own line so a copy of the command stays clean. */
function withEngine(text: string, engine: string): string {
  return engine ? `${text}\n${t("main.service.removalEngine", {engine})}` : text;
}

/** removedText's sentence about the volumes, for a plan that was read. */
function removedVolumesText(slug: string, plan: RemovalPlan, deleteData: boolean, present: string[] | null, cli: string, engine = ""): string {
  if (plan.routed) return withEngine(withCommands("main.service.removedRouted", {slug}, cli), engine);
  if (present === null) return withEngine(withCommands("main.service.removedUnchecked", {slug}, cli), engine);
  if (present.length > 0) {
    // Only present an actionable deletion command when the engine that holds the
    // inspected volumes is identified; without it, an operator in a shell aimed at
    // another engine could delete an unrelated volume with the same name.
    if (!engine) return t("main.service.removedKeptDataNoEngine", {slug, volumes: present.join(" ")});
    return withEngine(withCommands("main.service.removedKeptData", {slug, volumes: present.join(" ")}, cli), engine);
  }
  const folders = mounts(plan.binds).length > 0;
  if (deleteData) return t(folders ? "main.service.removedWithDataFoldersKept" : "main.service.removedWithData", {slug});
  return t(folders ? "main.service.removedFoldersKept" : "main.service.removedNothingKept", {slug});
}

/**
 * The plan of a routed service's copy through a proxy, removed in Fleet
 * (RemoveProxiedCopy). A routed service has no dashboard row, so that copy is all
 * there is of it, and its removal keeps its volumes whatever is answered: it gets
 * the routed question and message. null for a service with its own row, which
 * removing one of its copies does not remove.
 */
export function proxiedCopyPlan(slug: string, deployments: Pick<Deployment, "slug">[] | null | undefined): RemovalPlan | null {
  if ((deployments ?? []).some((deployment) => deployment.slug === slug)) return null;
  return { slug, name: slug, volumes: null, binds: null, catalogKnown: true, routed: true };
}

/** How far the user agreed to go. */
export type RemovalChoice = { deleteData: boolean; allowCritical: boolean };

/**
 * The two answers, turned into what the backend is allowed to do.
 *
 * Deleting data the catalog marks unrecoverable takes an extra yes that the runtime
 * checks for separately, and that yes is what the second question already asked for:
 * it names every volume and quotes what each one holds, so a user who says yes to it
 * has been told exactly what is lost. A third dialog on top would add no information,
 * and a dialog that adds no information is one people learn to click through.
 *
 * Saying no to the second question withdraws the permission entirely, which is why
 * allowCritical can never be true on its own.
 */
export function removalChoice(plan: RemovalPlan, deleteData: boolean): RemovalChoice {
  return {deleteData, allowCritical: deleteData && planHasCritical(plan)};
}
