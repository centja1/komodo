import { useExecute, usePermissions, useRead } from "@/lib/hooks";
import { useStack } from ".";
import { Types } from "komodo_client";
import {
  ActionIcon,
  Box,
  Button,
  HoverCard,
  List,
  Stack,
  Text,
} from "@mantine/core";
import { ICONS } from "@/lib/icons";
import ConfirmModalWithDisable from "@/components/confirm-modal-with-disable";
import { hexColorByIntention } from "mogh_ui";

/**
 * Shown when the Stack's compose / additional files have changed since
 * it was last deployed (info.changed_files). Clicking it redeploys:
 * 'DeployStackIfChanged' for files on host / repo Stacks, which only
 * deploys / restarts what the changes require, and a full 'DeployStack'
 * for UI defined Stacks, which 'DeployStackIfChanged' doesn't diff.
 */
export default function StackContentsChanged({
  id,
  small,
}: {
  id: string;
  small?: boolean;
}) {
  const { canExecute } = usePermissions({ type: "Stack", id });
  const { mutateAsync: deployIfChanged, isPending: deployIfChangedPending } =
    useExecute("DeployStackIfChanged");
  const { mutateAsync: deploy, isPending: deployPending } =
    useExecute("DeployStack");

  const deploying = useRead(
    "GetStackActionState",
    { stack: id },
    { refetchInterval: 5_000, enabled: !small && canExecute },
  ).data?.deploying;
  const pending = deployIfChangedPending || deployPending || deploying;

  const stack = useStack(id);
  const info = stack?.info;
  const state = info?.state ?? Types.StackState.Unknown;
  const changedFiles = info?.changed_files ?? [];

  if (
    !info ||
    changedFiles.length === 0 ||
    [
      Types.StackState.Deploying,
      Types.StackState.Down,
      Types.StackState.Unknown,
    ].includes(state)
  ) {
    return null;
  }

  const uiDefined = !info.files_on_host && !info.repo && !info.linked_repo;
  const color = hexColorByIntention("Warning");

  // No quick deploy action
  if (small || !canExecute) {
    return (
      <Box>
        <HoverCard>
          <HoverCard.Target>
            {small ? (
              <ActionIcon
                variant="outline"
                color={color}
                bd={"1px solid " + color}
                size="md"
              >
                <ICONS.ConfigChanged size="1rem" />
              </ActionIcon>
            ) : (
              <Button
                variant="outline"
                color={color}
                bd={"1px solid " + color}
                leftSection={<ICONS.ConfigChanged size="1rem" />}
              >
                Config Changed
              </Button>
            )}
          </HoverCard.Target>
          <HoverCard.Dropdown>
            <ChangedFiles files={changedFiles} />
          </HoverCard.Dropdown>
        </HoverCard>
      </Box>
    );
  }

  return (
    <Box>
      <ConfirmModalWithDisable
        title={
          <>
            Confirm <b>{uiDefined ? "Redeploy" : "Deploy If Changed"}</b>
          </>
        }
        confirmText={stack.name}
        icon={<ICONS.ConfigChanged size="1rem" />}
        targetProps={{
          variant: "outline",
          color,
          bd: "1px solid " + color,
        }}
        onConfirm={() =>
          uiDefined
            ? deploy({ stack: id, services: [] })
            : deployIfChanged({ stack: id })
        }
        loading={pending}
        topAdditonal={
          <Stack className="bordered-light" p="md" bdrs="md" gap="sm">
            <ChangedFiles files={changedFiles} />
            <Text size="sm" c="dimmed">
              {uiDefined
                ? "The compose file has been edited since the Stack was deployed. This redeploys the whole Stack."
                : "Only the services affected by these files are redeployed or restarted. See the Info tab for the diff."}
            </Text>
          </Stack>
        }
      >
        Config Changed
      </ConfirmModalWithDisable>
    </Box>
  );
}

function ChangedFiles({ files }: { files: string[] }) {
  return (
    <Stack gap="xs">
      <Text>
        File{files.length === 1 ? "" : "s"} changed since last deploy:
      </Text>
      <List>
        {files.map((file) => (
          <List.Item key={file}>
            <Text ff="monospace" size="sm">
              {file}
            </Text>
          </List.Item>
        ))}
      </List>
    </Stack>
  );
}
