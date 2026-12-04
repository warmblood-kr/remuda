Feature: Independent Remuda Node and Browser distribution

  Scenario: List sessions with a CLI-only installation
    Given the Remuda CLI is installed without a local daemon
    When the user runs "remuda ls"
    Then the command reports that no local daemon is running
    And the command does not start a daemon

  Scenario: Install a Browser alongside an existing Node
    Given the Remuda CLI and Node are installed
    And a compatible Browser build is available on the nightly channel
    When the user runs "remuda app browser install --channel nightly"
    Then the CLI verifies and installs the Browser build
    And the installed CLI, daemon, and session host binaries retain their contents

  Scenario: Publish a desktop Browser-only change
    Given a push to main changes only desktop Browser source
    When the release workflows evaluate the changed paths
    Then the Browser nightly workflow runs
    And the Node nightly workflow does not run
